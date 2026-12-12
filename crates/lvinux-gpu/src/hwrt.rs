//! Hardware ray-tracing support (DXR 1.1: native BLAS/TLAS builds via
//! `ID3D12Device5` / `ID3D12GraphicsCommandList4` and SM 6.6 `RayQuery`
//! execution on the host GPU's RT cores).
//!
//! Gated behind `LVINUX_HW_RT=1`. When enabled and the host GPU supports
//! `D3D12_RAYTRACING_TIER_1_1`, LVInux intercepts `XboxBvhBuilder.dll` via
//! HLE, builds native host BLASes and TLASes keyed by console GPU VA, remaps
//! TLAS `D3D12_RAYTRACING_INSTANCE_DESC::AccelerationStructure` addresses on
//! the GPU with a tiny compute shader, and hands host TLAS GPU VAs to lifted
//! `RayQuery` trace shaders.
//!
//! Ported from Leslie-d-a/VIctory-NVIDIA-HWRT 61e389e0 + 5f55bca8 (hwrt branch
//! 7fdb87fa); original by dakisback2/LVInux-Nvidia-Linux ecc49d5b and 72f8316a
//! (GPL-3.0). Adapted to this tree: its descriptor views, residency books and
//! counters.
//!
//! What the card is given is made safe at each build (#3706, a device removal
//! after minutes with no command of the title's among those it stopped):
//! - indices are copied on the card and a triangle naming a vertex at or past
//!   `VertexCount` becomes `0,0,0` (`clamp_ib`), at every build and refit,
//!   whatever the CPU could read of the title's buffer, and a geometry that
//!   cannot be given keeps its place as an inactive one, so `GeometryIndex`
//!   stays the title's (idea from mrvdkpro/LVInux-NativeRT);
//! - positions that are not finite or farther than 1e10 become NaN, which DXR
//!   takes for an inactive triangle (`copy_vb`, and [`sane_position`] for the
//!   vertices decoded here) (idea from mrvdkpro/LVInux-NativeRT);
//! - every build has scratch and instance memory of its own, used again only
//!   once the list that used it has run its last time ([`LeasePool`]), and a
//!   TLAS keeps the BLASes it may name until it is built again or let go
//!   (idea from akimfomin/VIctory-NVIDIA-Lab issue #8 (TuxBox #455)).
//! - `LVINUX_HW_RT_BLAS_FRESH=1` gives every BLAS build a buffer of its own,
//!   as `LVINUX_HW_RT_TLAS_FRESH` does for top levels and for the same
//!   reason: lists are recorded on several threads in another order than they
//!   run, so a build recorded before a reader can rebuild in place the buffer
//!   that reader (a frame's tracing, or a TLAS naming the structure) still
//!   reads. A refit is not a build: a `PERFORM_UPDATE` one may update its
//!   source in place (destination and source the same buffer), and one whose
//!   destination is a fresh buffer reads the source it was recorded with —
//!   the source's entry is cloned from the map before the fresh destination
//!   replaces it, that entry's buffer is kept on the list, and it is passed as
//!   `SourceAccelerationStructureData`, which DXR lets differ from the
//!   destination.
//! - `LVINUX_AS_POOL=1` (off): the buffer of a TLAS that has been retired past
//!   the last submission that could read it is kept, by size, and the next
//!   TLAS build takes the smallest one big enough instead of creating a new
//!   committed buffer. With `LVINUX_HW_RT_TLAS_FRESH=1` (a buffer of its own
//!   per build) run #5 measured 30,849 TLAS buffers of 4 MiB = 120.5 GiB of
//!   create/delete churn in 8.5 minutes, ~59 a second around the fault
//!   (target/mapping-churn-plan.md §1), and on 2026-12-07 the NVIDIA module
//!   died in its own mapping tree with the card 1,983 MB over its budget
//!   (the trace appended to that plan). A buffer enters the pool only where
//!   it would have been freed — the retire queue's fence plus burial lag
//!   ([`crate::host::retire`]) — so a new build still gets a buffer no
//!   submission in flight can name, and every buffer was already past the
//!   last submission that could read the structure it held: the reason
//!   `TLAS_FRESH` exists is kept, not weakened. A pooled buffer also carries
//!   the `BlasRefs` of its last build ([`PooledAs`]): a descriptor slot is
//!   rewritten in place and a submission in flight may read the new value
//!   before the new build has run, so the stale top level the buffer holds
//!   must name only live BLAS buffers, never freed memory. BLAS buffers are
//!   not pooled: `BlasRefs` and `Shown` clones outlive the [`HostAs`] and may
//!   still be read by a TLAS or table in flight, which a pooled buffer handed
//!   to a new build would break. The pool is capped by kind and by size
//!   bucket, and it drains while the card is at or over the budget the pools
//!   are sized from; `ASMADE`/`ASREUSED` by kind, and what the pool kept and
//!   let go, are on the `hardware RT inputs` report line with it.
//! - the periodic report carries the extrema of the quant24 geometry decoded
//!   since the last line — the widest AABB any one geometry spanned, and the
//!   largest |component|, each with the console vertex buffer that gave it
//!   (`LVINUX_HW_RT_EDGE`, on unless `0`): a world-sized decoded extent is
//!   what the giant triangle slivers seen in play with hardware RT would look
//!   like from here.
//! - `LVINUX_HW_RT_DRAIN=1` (diagnostic, off): before a translation-time
//!   native decode — a quant24 vertex buffer, a meshlet index buffer, or the
//!   plain index buffer's `max_index` hint — wait until every submission made
//!   before it has executed. Those decodes read raw title memory when the
//!   build is recorded, while a submission the title made earlier may still
//!   hold work that writes that memory (`LVINUX_ASYNC_SUBMIT`, the relay, or
//!   simply a list another thread has not submitted yet): the bytes baked
//!   into a BLAS are then whatever the buffer held at that moment. This is
//!   the cheap discriminator for the ranked #1 hypothesis for the giant
//!   triangle slivers (clusters fixed in world position, blinking at the
//!   ~30/s rebuild cadence): with the drain on, the bytes read at translation
//!   are as of the last executed submission.
//! - `LVINUX_HW_RT_LATE_READ=1` (off): the content-derived bytes of a quant24
//!   vertex buffer (its header's bias, scale and swizzle, and the vertices)
//!   and of a meshlet index buffer (header words, packed triangles, vertex
//!   indices) are decoded as the list is submitted, not as it is recorded. A
//!   region of the batch's staging block is reserved at translation from the
//!   title's structural counts and zeroed; `plane_upload`'s fill step — which
//!   runs at submission, before the list is executed — decodes into it, so
//!   the BLAS gets what the last executed submission left. Counts, formats
//!   and flags the title supplied stay at translation. The plain index
//!   buffer's `max_index` widening cannot move: its answer is baked into the
//!   build's `VertexCount` and into the clamp dispatch recorded at
//!   translation, so the switch leaves the scan out and the title's count
//!   stands.
//! - per-draw top-level lookups (`tlas_gpu_va`, called from `draw.rs` for
//!   every draw that binds a TLAS) read a tiny mirror of the live TLASes
//!   ([`HwRtManager::tlas_map`], 1-4 entries) instead of taking `as_map`'s
//!   read lock, which BLAS builds hold for writing: ReTerry `cc56c98`
//!   (v0.9.0 `hwrt.rs:2820`). The mirror keeps each buffer alive, so a
//!   replaced entry's buffer is retired past the fences rather than dropped;
//!   a lookup keeps its buffer on the list once per list ([`HostList::first_use`])
//!   instead of once per draw. A build that records no `g_used` mark uses
//!   `remap_fast`, a second entry of [`REMAP_HLSL`] with no mark and no
//!   `g_stats` atomics: on the frames without a sample
//!   (`LVINUX_HW_RT_FEEDBACK_STRIDE=1`: three of four) the card's
//!   masked-instance count is then not sampled (the price upstream pays for
//!   the same entry).
//! - `LVINUX_HW_RT_CONTENT_SKIP` (off by default): `1` leaves a TLAS build
//!   in place when its recorded content is provably unchanged — the same
//!   instance-descriptor copy revision (with nothing new on the title side),
//!   the same count and flags, the same host buffer, and the BLAS table at
//!   the same generation — and caps builds+rehydrates at 24 a frame
//!   (AMD-4K `d663734`, `rtas.rs:95`, `:1795-1871`). `report` makes and
//!   counts the decisions and builds anyway. The signature is recorded as
//!   the list is submitted, so a build recorded into a list the title resets
//!   without submitting can never make a later build skip a structure no
//!   build produced.
//! - `LVINUX_RT_FAST_TRACE=0|1|all|report` (off by default): `PREFER_FAST_TRACE`
//!   in place of `PREFER_FAST_BUILD` on the builds it covers (mode 1: top
//!   levels and bottom levels without `ALLOW_UPDATE`; `all`: every build),
//!   applied at the prebuild and the build alike so the sizes the title is
//!   told fit, an update keeping the flags of the build it updates
//!   (gimmzy/larp `LARP_RT_FAST_TRACE`, `renderfast.rs:196-250`, used at
//!   `rt.rs:2723`). `report`/`0` keep the title's flags and count the builds
//!   by kind every 5 s; only `1`/`all` replace a flag, so `report`'s changed
//!   count stays 0 — it does not predict what a later `1` would change.
//! - `LVINUX_HW_RT_REHYDRATE_FULL` (off by default): a rehydrate
//!   (`RehydrateRaytracingAccelerationStructureBatched2X`) whose inputs the
//!   layer has already built a bottom level from takes that structure at its
//!   new console address instead of a build on the card. The key is the
//!   build's descriptor words — buffer addresses out, so a reload elsewhere
//!   matches — and every byte of the title-memory spans its decode reads: a
//!   quant24 vertex buffer with its 32-byte header, and a meshlet index
//!   buffer with its header, meshlets, packed triangles and the vertex
//!   indices they reach; the whole material is hashed with blake3 and every
//!   hit is verified by comparing the stored bytes with the title's byte for
//!   byte — a difference builds again and replaces the entry (the
//!   sampled-key design this replaces could not tell two inputs apart:
//!   `target/nogo-audit.md` N6(i)). A built structure is kept only when the
//!   material read again after the build's geometry was decoded is still the
//!   key's bytes: a title write in between built what the key does not
//!   describe, and that structure is not kept. Only rehydrates of the title's
//!   quant24/meshlet forms are keyed: a plain-format buffer, a transform and
//!   a procedural geometry reach the card through a shadow copy, whose bytes
//!   this key cannot compare at translation, and `LVINUX_HW_RT_LATE_READ`
//!   reads the spans after translation; all are counted and built as
//!   before. Kept in memory up to 64 MiB (material plus the structures it
//!   holds), least recently used first out; a kept structure is served only
//!   once the list that built it has been submitted. The periodic
//!   `hardware RT rehydrate cache` line counts what was keyed, served and
//!   why not.
//! - `LVINUX_AS_DEMOTE` (on unless `0`): an updatable bottom level the title
//!   has stopped using — no build or refit request and no TLAS naming it for
//!   `LVINUX_AS_DEMOTE_FRAMES` frames (300: five seconds at 60 fps, ten at
//!   30) — is built again in full without `ALLOW_UPDATE`, so the buffer's
//!   update reservation is not carried. The rewrite is exact by
//!   construction: it is issued only when the reuse key of the structure's
//!   last submitted build still describes every input range at the same
//!   shadow revision ([`BlasKey`], [`stamps_of`], [`unchanged_stamps`]), so
//!   the bytes the rebuild reads are the bytes that build read. A refit
//!   request afterwards finds a source without `ALLOW_UPDATE` and is built in
//!   full (`hwrt.rs:7101-7177`), as DXR requires: only a structure built
//!   with `ALLOW_UPDATE` may be updated. VIctory-xmem's `HWRT DEMOTE`
//!   (`crates/victory-gpu/src/hwrt.rs:1617-1637`, `docs/HWRT.md:30`)
//!   measured 1,695 MB -> 455 MB on an RX 9070 XT; its kept sanitised
//!   `Inputs` are the fork's answer to the same exactness question, which
//!   this tree answers with the shadow stamps because the tap here does not
//!   keep those copies.
//! - spare build memory ([`LeasePool`]) nobody takes for
//!   `LVINUX_AS_IDLE_SECS` seconds (10; `0` disables) is let go as the next
//!   piece is given back, in addition to the cap and the card-budget trim
//!   ([`LeasePool::trim_aged`]). Fork
//!   `crates/victory-gpu/src/hwrt.rs:1273,1348-1379` (VIctory-xmem, Tim van
//!   Oudheusden `0540cc2`).
//! - `LVINUX_AS_SIZE_BATCH` (on unless `0`): adjacent postbuild-info queries
//!   of one type whose output fills one staging slot are emitted in a single
//!   `EmitRaytracingAccelerationStructurePostbuildInfo` call, up to 32, then
//!   copied to their own structures under one barrier pair. D3D12 defines the
//!   batched output as a contiguous array, one output structure per source in
//!   order, so a result never takes another structure's place
//!   ([`size_query_runs`]). Fork
//!   `crates/victory-gpu/src/hwrt.rs:4062-4098` (`VICTORY_HW_RT_WAVE_SIZES`,
//!   Tommie Hansen PR #913).

// The `XboxBvhBuilder` entry points take the title's pointers as the DLL's do
// (`lvinux-hle`'s `xboxbvh` calls them from its exports), as `descriptor.rs`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use crate::host::{HostList, host, retire, retire_resource};
use crate::object::{E_INVALIDARG, HRESULT, S_OK, This};

/// `LVINUX_HW_RT=1` (off by default; being measured): hardware ray tracing.
/// The title's `XboxBvhBuilder` calls (`lvinux-hle`'s `xboxbvh` module, in
/// place of the title's DLL) become DXR 1.1 structures built by the host, and
/// the translator lifts the console's traversal loops to `RayQuery`
/// (`lvinux_shader::emit::hw_rt`, the same variable). Not with
/// `LVINUX_BVH_BUILDER=1`: the DLL is replaced, so its builder never runs;
/// with both set hardware ray tracing is kept and `LVINUX_BVH_BUILDER` is
/// made `0` here, at load, before anything reads it.
pub fn requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LVINUX_HW_RT").is_some_and(|v| v == "1");
        if on && std::env::var_os("LVINUX_BVH_BUILDER").is_some_and(|v| v == "1") {
            tracing::warn!(
                "LVINUX_HW_RT=1 with LVINUX_BVH_BUILDER=1: hardware ray tracing kept, the title's structure builder off"
            );
            // SAFETY: read once at load (the HLE module list), before the
            // threads that read the builder's switch run.
            unsafe { std::env::set_var("LVINUX_BVH_BUILDER", "0") };
        }
        if on && std::env::var_os("LVINUX_BVH_MISS").is_some_and(|v| v != "1") {
            tracing::warn!(
                "LVINUX_BVH_MISS=0 overridden: with LVINUX_HW_RT=1 the console structures are never written, so loops left on the software walk miss every node"
            );
        }
        if on && !lvinux_shader::emit::hw_rt_lift() {
            tracing::warn!(
                "LVINUX_HW_RT_LIFT=0 (diagnostic): structures built as usual, no traversal loop lifted, every ray misses"
            );
        }
        on
    })
}

/// Whether per-frame dynamic BLAS `PERFORM_UPDATE` refits are enabled
/// (on by default when `LVINUX_HW_RT=1`; set `LVINUX_HW_RT_REFIT=0` to
/// force full BLAS rebuilds).
fn blas_refit_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_HW_RT_REFIT").is_none_or(|v| v != "0"))
}

/// `LVINUX_HW_RT_TLAS_FRESH` (off by default here; on unless `0` upstream, in
/// Darner, after a ~1.5 h hardware-RT run with it went without the device
/// hang it otherwise met, #567): every TLAS build gets a buffer of its own
/// instead of rebuilding the last one in place. A TLAS copy makes its
/// destination name the source's buffer at record time, and lists are
/// recorded on several threads in another order than they run: a build
/// recorded before the copy rebuilds in place the buffer that the copy's
/// readers (a frame's tracing, perhaps on another queue) still read. The old
/// buffers go when no list keeps them.
fn tlas_fresh() -> bool {
    let on = crate::asked_for!("LVINUX_HW_RT_TLAS_FRESH");
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(on, "hwrt: every TLAS build gets a buffer of its own (LVINUX_HW_RT_TLAS_FRESH)")
    });
    on
}

/// `LVINUX_HW_RT_BLAS_FRESH` (off by default): every BLAS build gets a
/// buffer of its own instead of rebuilding the last one in place, as
/// [`tlas_fresh`] does for top levels. Lists are recorded on several threads
/// in another order than they run: a build recorded before a reader of the
/// previous content (a frame's tracing on another queue, or a TLAS naming the
/// structure) can rebuild in place the very buffer that reader still reads.
/// TLAS had this switch; BLAS did not. The old buffers go when no list keeps
/// them.
fn blas_fresh() -> bool {
    let on = crate::asked_for!("LVINUX_HW_RT_BLAS_FRESH");
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(on, "hwrt: every BLAS build gets a buffer of its own (LVINUX_HW_RT_BLAS_FRESH)")
    });
    on
}

/// Whether a request at an address may rebuild the structure already mapped
/// there in place: never when the request itself says so (`force_new`), nor
/// when the switch for its kind asks for a buffer of its own (`fresh`:
/// [`tlas_fresh`] for a TLAS, [`blas_fresh`] for a BLAS — the caller reads
/// the one its `kind` names and passes the answer; the rule here is the
/// same for either kind).
fn reuse_in_place(force_new: bool, fresh: bool) -> bool {
    !force_new && !fresh
}

/// Whether the structure already at a console address may be rebuilt in place
/// ([`HwRtManager::alloc_or_reuse_as`]) while `holders` `Arc`s name it and a
/// copy may alias its buffer (`copied`).
///
/// A TLAS: unless a copy aliases it ([`HostAs::copied`]). A second recording
/// thread's local `Arc` does **not** stop the reuse: with `LVINUX_THIN=1` two
/// workers that enter the same TLAS build within ~0.5 ms made
/// `Arc::strong_count` 2, which was read as "shared", so each made a fresh
/// unbuilt 4 MiB TLAS and pointed live shader-visible SRV descriptors at it
/// while earlier frames were tracing the old buffer: `nvlddmkm` Event 13 (SM
/// warp exception: MMU fault), `0x887A0006` (Darner `353404b`). A BLAS: only
/// while no holder beyond the map keeps its `Arc` (a copy, a refit source, a
/// table in flight).
const fn may_reuse_in_place(kind: AsKind, copied: bool, holders: usize) -> bool {
    match kind {
        AsKind::Tlas => !copied,
        AsKind::Blas => holders == 1,
    }
}

/// `LVINUX_HW_RT_REFIT_BUILT` (off by default here; on unless `0` upstream,
/// in Darner): a refit reads only a source whose build has been submitted.
///
/// An entry is in the map from when its build is recorded, but lists are
/// recorded on several threads and submitted in the title's order, so a refit
/// could name a source whose build was in a list submitted after the refit's,
/// or in one never submitted. The refit then read whatever the source's
/// memory held: zeros in a new committed buffer, or in reused units of a
/// shared heap the tree of the BLAS placed there before. Such a request is
/// built anew instead, as one that matches no source. (Dozens a minute on an
/// RX 7900 XTX in play. On their own they were not the cause of the "device
/// hung" seen there with hardware RT.)
fn refit_sources_built() -> bool {
    let on = crate::asked_for!("LVINUX_HW_RT_REFIT_BUILT");
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(on, "hwrt: refits only from sources already sent (LVINUX_HW_RT_REFIT_BUILT)")
    });
    on
}

/// Whether a refit may read a source with this `built` mark
/// ([`refit_sources_built`]): with the switch off, any source, as before.
fn refit_may_read(built: bool, only_built: bool) -> bool {
    built || !only_built
}

/// Whether a refit may read `src` ([`refit_sources_built`]). Counts the refits
/// built anew instead, and logs the first eight and then every power of two.
fn source_built(src: &HostAs) -> bool {
    if refit_may_read(src.built.load(Ordering::Acquire), refit_sources_built()) {
        return true;
    }
    static UNBUILT: AtomicU64 = AtomicU64::new(0);
    let n = UNBUILT.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::info!(
            refits = n,
            source = format_args!("{:#x}", src.gpu_va),
            "hwrt: a refit's source not built yet (its build not sent): built anew instead (LVINUX_HW_RT_REFIT_BUILT)"
        );
    }
    false
}

/// A number no other build of this process has had, for
/// [`HostAs::build_token`]; never 0, which means no build.
fn next_build_token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // 1..=2^61-1, the range [`build_token_key`] leaves room for.
    NEXT.fetch_add(1, Ordering::Relaxed) % ((1 << 61) - 1) + 1
}

/// The [`HostList::first_use`] key naming the build `token` in the recording
/// that took it. A namespace of its own above the pointer-shaped keys
/// (`2 << 61`; this module's other key is `1 << 61`), so the build marks and
/// the kept-resource marks cannot be read as each other.
fn build_token_key(token: u64) -> usize {
    (2usize << 61) | (token as usize & ((1usize << 61) - 1))
}

/// Whether the recording `list` (`this_list`) took the build whose token is
/// `at` ([`HostAs::build_token`]): the last build of the structure was
/// recorded into a recording of this very host list (`build_in`), and that
/// recording's set still holds its token ([`HostList::first_use`]). The set
/// goes at the list's reset, so a build of an earlier recording of the same
/// host list is not found.
///
/// The probe itself inserts the token ([`HostList::first_use`]); when it was
/// not there, `at` is moved to a token no set holds, or a later copy would
/// read the probe's own insert as a build. A copy in another list returns
/// before the probe: it cannot disturb the recording that took the build.
fn build_in_recording(build_in: usize, at: &AtomicU64, this_list: usize, first_use: impl FnOnce(usize) -> bool) -> bool {
    if build_in == 0 || build_in != this_list {
        return false;
    }
    let token = at.load(Ordering::Acquire);
    if token == 0 {
        return false;
    }
    if !first_use(build_token_key(token)) {
        return true;
    }
    // The token was from an earlier recording of this same host list (reset
    // since): the probe inserted it, so move to a token no set holds.
    let _ = at.compare_exchange(token, next_build_token(), Ordering::AcqRel, Ordering::Acquire);
    false
}

/// Notes, in `list`'s recording, that a build of `as_` was recorded into it:
/// a token no other build has had goes on the structure with the recording's
/// host list, and in the recording's set ([`HostList::first_use`]), so a copy
/// later in the same list may alias the buffer ([`copy_may_alias`]).
fn note_build_recorded(list: &HostList, as_: &HostAs) {
    let token = next_build_token();
    as_.build_token.store(token, Ordering::Release);
    as_.build_in.store(std::ptr::from_ref(list) as usize, Ordering::Release);
    list.first_use(build_token_key(token));
}

/// Whether a copy's destination may alias the source structure's buffer: the
/// source's last build was submitted (`built`: the buffer holds a structure
/// some submitted build produced), or it was recorded into the copying
/// recording (`recorded`: its commands run before the copy's readers). A
/// build recorded into another list, which may be submitted after the copy's
/// ([`refit_sources_built`]'s hazard, `hwrt.rs:277-296`), is neither: the
/// destination would name a buffer no submitted build produced, so the copy
/// is skipped instead.
const fn copy_may_alias(built: bool, recorded: bool) -> bool {
    built || recorded
}

/// Whether a switch here is on: exactly `1`, as `asked_for!`'s rule. A pure
/// function so the decision can be tested without the process environment.
fn switched_on(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// The environment leg of a switch here: exactly `1` turns it on; with
/// `LVINUX_AB` naming it (diagnostics/ab builds) the bit it picks is kept for
/// the live read.
fn switch_value(name: &str) -> Result<bool, u32> {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(bit) = crate::ab::bit(name) {
        return Err(bit);
    }
    Ok(switched_on(std::env::var_os(name).as_deref()))
}

/// `LVINUX_HW_RT_CONTENT_SKIP` (off by default): `1` leaves a top-level
/// build in place when its recorded content is provably unchanged and caps
/// builds+rehydrates at [`GOVERNED_BUILDS_PER_FRAME`] a frame; `report`
/// makes and counts those decisions and builds anyway. See the module docs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ContentSkip {
    Off,
    Report,
    On,
}

/// The environment leg of [`ContentSkip`]. Unlike the `asked_for!` switches
/// this one takes `report`, so it parses its own value; any other spelling is
/// off, with one warning.
fn content_skip() -> ContentSkip {
    static MODE: OnceLock<ContentSkip> = OnceLock::new();
    *MODE.get_or_init(|| {
        let Some(value) = std::env::var_os("LVINUX_HW_RT_CONTENT_SKIP") else {
            return ContentSkip::Off;
        };
        let mode = match value.to_str().map(str::trim) {
            Some("1") | Some("on") | Some("ON") => ContentSkip::On,
            Some("report") | Some("REPORT") => ContentSkip::Report,
            Some("0") | Some("off") | Some("OFF") | Some("") => ContentSkip::Off,
            _ => {
                tracing::warn!(
                    value = ?value,
                    "hwrt: LVINUX_HW_RT_CONTENT_SKIP is 0, 1 or report; this value is off"
                );
                return ContentSkip::Off;
            }
        };
        if mode != ContentSkip::Off {
            tracing::info!(
                mode = ?mode,
                cap = if mode == ContentSkip::On { GOVERNED_BUILDS_PER_FRAME } else { BUILDS_PER_FRAME },
                "hwrt: top levels are left in place when their recorded content and the BLAS table are \
                 unchanged (LVINUX_HW_RT_CONTENT_SKIP)"
            );
        }
        mode
    })
}

/// `LVINUX_RT_FAST_TRACE` (off by default): `PREFER_FAST_TRACE` in place of
/// `PREFER_FAST_BUILD` on the builds [`fast_trace_flags`] covers; `report`
/// keeps the title's flags and counts the builds by kind, its changed count
/// staying 0 (only `1`/`all` replace a flag; `report` does not predict what a
/// later `1` would change). `0` is off, not gimmzy's counting mode: their
/// `0`/`report` both count, and here the counting mode has its own word.
/// See the module docs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FastTrace {
    Off,
    Report,
    /// Top levels and bottom levels built without `ALLOW_UPDATE`.
    Mode1,
    All,
}

fn fast_trace() -> FastTrace {
    static MODE: OnceLock<FastTrace> = OnceLock::new();
    *MODE.get_or_init(|| {
        let Some(value) = std::env::var_os("LVINUX_RT_FAST_TRACE") else {
            return FastTrace::Off;
        };
        let mode = match value.to_str().map(str::trim) {
            Some("1") => FastTrace::Mode1,
            Some("all") | Some("ALL") | Some("2") => FastTrace::All,
            Some("report") | Some("REPORT") => FastTrace::Report,
            Some("0") | Some("off") | Some("OFF") | Some("") => return FastTrace::Off,
            _ => {
                tracing::warn!(
                    value = ?value,
                    "hwrt: LVINUX_RT_FAST_TRACE is 0, 1, all or report; this value is off"
                );
                return FastTrace::Off;
            }
        };
        tracing::info!(
            mode = ?mode,
            "hwrt: builds take PREFER_FAST_TRACE in place of PREFER_FAST_BUILD where the switch covers \
             them (LVINUX_RT_FAST_TRACE)"
        );
        mode
    })
}

/// `LVINUX_HW_RT_DRAIN` (diagnostic, off by default): before a
/// translation-time native decode, wait until every submission made before it
/// has executed. See the module docs for why the decode order matters.
fn drain_wanted() -> bool {
    static ASKED: OnceLock<Result<bool, u32>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| switch_value("LVINUX_HW_RT_DRAIN"));
    match asked {
        Ok(on) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(on, "hwrt: a translation-time decode waits for the submissions before it (LVINUX_HW_RT_DRAIN)")
            });
            on
        }
        #[cfg(any(feature = "diagnostics", feature = "ab"))]
        Err(bit) => crate::ab::on(bit),
        #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
        Err(_) => false,
    }
}

/// `LVINUX_HW_RT_LATE_READ` (off by default): quant24 vertex bytes and
/// meshlet index bytes are decoded as the list is submitted, not as it is
/// recorded. See the module docs.
fn late_read() -> bool {
    static ASKED: OnceLock<Result<bool, u32>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| switch_value("LVINUX_HW_RT_LATE_READ"));
    match asked {
        Ok(on) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(on, "hwrt: quant24 vertex and meshlet index bytes are decoded as the list is submitted (LVINUX_HW_RT_LATE_READ)")
            });
            on
        }
        #[cfg(any(feature = "diagnostics", feature = "ab"))]
        Err(bit) => crate::ab::on(bit),
        #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
        Err(_) => false,
    }
}

/// Whether a geometry's translation reads title memory at all: a quant24
/// vertex buffer, a meshlet index buffer, or a plain index buffer (whose
/// `max_index` hint is scanned). [`prepare_triangles`] drains first when one
/// does (`LVINUX_HW_RT_DRAIN`).
fn reads_title_content(vertex_format: u32, index_format: u32, index_buffer: u64) -> bool {
    vertex_format == TITLE_QUANT24_VFMT || index_format == TITLE_MESHLET_IFMT || index_buffer != 0
}

/// Waits until every submission made before this call has executed: what a
/// title queue still holds goes to the card (each submission is waited for as
/// it runs, `Host::execute`), then the flights sent ahead are settled
/// (`LVINUX_LATE_WAIT`).
///
/// Called from a thread that records lists, under the title list's own state
/// lock (`run_external`'s `with_state`), and holding none of this module's
/// locks: [`prepare_triangles`] is entered without one (`execute_blas_batch`
/// takes its tables only around them), nor does the submission path take the
/// recording state lock, so the waits cannot deadlock against either. The
/// drain's own waits are the queue line's and the submission lock's, both of
/// which the threads that hold them release without needing anything this
/// thread holds.
///
/// With `LVINUX_THIN` the lane thread itself translates the lists: a drain
/// there finds its own thread in the line and does nothing
/// (`queue::no_drain_here`), so the diagnostic tells nothing in that mode.
fn drain_submitted_work() {
    #[cfg(windows)]
    {
        crate::queue::before_sync();
        crate::host::settle_now(crate::host::WHY_SYNC);
    }
}

/// Whether a BLAS whose request and input copies have not changed since it
/// was built is left in place instead of built or refit again
/// (`LVINUX_SKIP_UNCHANGED_BLAS=1`, off by default).
///
/// The key is the request (field for field) and the revision of every shadow
/// copy the build read (`Shadow::revision`): a global monotonic stamp bumped
/// at every tracked write of a copy, so the same stamps mean the same bytes,
/// and a copy that cannot give a stamp (in place, CPU-mapped card memory) is
/// never reused. A title write not yet copied has not bumped the stamp:
/// `Shadow::nothing_new` answers that half, and any range it cannot answer
/// for is a rebuild too.
fn skip_unchanged_blas() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_SKIP_UNCHANGED_BLAS").is_some_and(|v| v == "1"))
}

/// Whether a request can be keyed at all: a BLAS with no postbuild answers
/// owed, not a rehydrate, and — for a refit — one that updates the structure
/// in place. A refit from another structure reads that structure's bytes as
/// well, and those are not this request's inputs to key.
fn request_keyable(b: &OwnedBuild) -> bool {
    b.dest_va != 0
        && !b.is_tlas
        && !b.is_rehydrate
        && b.postbuild.is_empty()
        && (b.flags & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32 == 0
            || b.source_va == b.dest_va)
}

/// Whether `a` and `b` are the same request, field for field.
fn same_request(a: &OwnedBuild, b: &OwnedBuild) -> bool {
    a.dest_va == b.dest_va
        && a.source_va == b.source_va
        && a.is_tlas == b.is_tlas
        && a.is_rehydrate == b.is_rehydrate
        && a.flags == b.flags
        && a.num_descs == b.num_descs
        && a.instance_descs_va == b.instance_descs_va
        && a.postbuild == b.postbuild
        && a.geometries.len() == b.geometries.len()
        && a.geometries.iter().zip(&b.geometries).all(|(a, b)| same_geometry(a, b))
}

fn same_geometry(a: &OwnedGeometry, b: &OwnedGeometry) -> bool {
    match (a, b) {
        (
            OwnedGeometry::Triangles {
                flags: af,
                transform3x4: at,
                index_format: aif,
                vertex_format: avf,
                index_count: aic,
                vertex_count: avc,
                index_buffer: aib,
                vertex_buffer: avb,
                vertex_stride: avs,
            },
            OwnedGeometry::Triangles {
                flags: bf,
                transform3x4: bt,
                index_format: bif,
                vertex_format: bvf,
                index_count: bic,
                vertex_count: bvc,
                index_buffer: bib,
                vertex_buffer: bvb,
                vertex_stride: bvs,
            },
        ) => {
            af == bf
                && at == bt
                && aif == bif
                && avf == bvf
                && aic == bic
                && avc == bvc
                && aib == bib
                && avb == bvb
                && avs == bvs
        }
        (
            OwnedGeometry::Aabbs { flags: af, count: ac, start_address: aa, stride: asd },
            OwnedGeometry::Aabbs { flags: bf, count: bc, start_address: ba, stride: bsd },
        ) => af == bf && ac == bc && aa == ba && asd == bsd,
        _ => false,
    }
}

/// The revision of every shadow copy `ranges` names, `None` when one has no
/// copy, no revision (in place, CPU-mapped card memory, never made), or the
/// title side has new bytes to copy ([`Shadow::nothing_new`]): only copies
/// that are wholly accounted for can key a build.
fn stamps_of(ranges: &[(u64, u64)]) -> Option<Vec<u64>> {
    ranges
        .iter()
        .map(|&(address, len)| {
            let sh = crate::shadow::peek(address, len)?;
            let stamp = sh.revision(address, len)?;
            sh.nothing_new(address as usize, len as usize).then_some(stamp)
        })
        .collect()
}

/// Whether the stamps read now are the ones recorded when the structure was
/// built. Any absent stamp is a rebuild.
fn unchanged_stamps(recorded: &[u64], now: Option<Vec<u64>>) -> bool {
    now.is_some_and(|now| now == recorded)
}

// ---------------------------------------------------------------------------
// Rehydrated structures kept by their full inputs (`LVINUX_HW_RT_REHYDRATE_FULL`)
// ---------------------------------------------------------------------------

/// The most the rehydrate cache keeps alive: material bytes plus the host
/// structures they built. Past it the least recently used entries go.
const REHYDRATE_FULL_BYTES: u64 = 64 << 20;

/// The most one rehydrate's material may be: a third of the whole bound, so
/// the structure it built has room beside it, and a span the title's garbage
/// names cannot make the key read and hash an unbounded buffer.
const REHYDRATE_FULL_MATERIAL: u64 = 24 << 20;

/// What one geometry's identity words take: flags, formats and counts
/// (5 × u32), the vertex stride (u64) and the meshlet flag (u8). Counted in
/// the material's running total as it is appended, so the bound covers every
/// byte that is hashed.
const REHYDRATE_IDENTITY_GEOMETRY: u64 = 5 * 4 + 8 + 1;

/// Begins every material: an entry made by another version of this rule is
/// never compared as one of this version's.
const REHYDRATE_MAGIC: &[u8] = b"LVINUX HW RT rehydrate full content v1";

/// `LVINUX_HW_RT_REHYDRATE_FULL` (off by default): a rehydrate whose inputs
/// the layer has already built a bottom level from takes that structure at
/// its new console address instead of a build on the card. See the module
/// docs.
fn rehydrate_full() -> bool {
    let on = crate::asked_for!("LVINUX_HW_RT_REHYDRATE_FULL");
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            on,
            "hwrt: rehydrated structures are kept by their full inputs and byte-verified before reuse \
             (LVINUX_HW_RT_REHYDRATE_FULL)"
        )
    });
    on
}

/// Whether two materials are the same bytes. A `const fn` so a sabotage of the
/// verification fails the build's own const assertions (this module's tests
/// only compile on a Windows host).
const fn material_same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Why a rehydrate is not keyed. Counted per report line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unkeyed {
    /// `LVINUX_HW_RT_LATE_READ=1`: the bytes are decoded as the list is
    /// submitted, after a key taken at translation would have read them.
    LateRead,
    /// A vertex or index buffer the build reads through a shadow copy: the
    /// bytes that feed the card are the copy's, not title memory's here.
    PlainInput,
    /// A procedural (AABB) geometry.
    Procedural,
    /// A geometry with a transform: its 48 bytes reach the card through a
    /// shadow copy refreshed at submission, not from the bytes this key can
    /// compare at translation.
    Transform,
    /// Counts, formats or a header the build would give inactive, or one the
    /// build refuses.
    BadShape,
    /// A span the key must cover cannot be read now.
    Unreadable,
    /// One material (or a material plus its structure) larger than the
    /// cache's whole bound.
    TooBig,
    /// Postbuild info owed: the title reads the structure's size back.
    Postbuild,
}

impl Unkeyed {
    /// This reason's counter slot after [`RH_UNKEYED`].
    const fn index(self) -> usize {
        match self {
            Unkeyed::LateRead => 0,
            Unkeyed::PlainInput => 1,
            Unkeyed::Procedural => 2,
            Unkeyed::Transform => 3,
            Unkeyed::BadShape => 4,
            Unkeyed::Unreadable => 5,
            Unkeyed::TooBig => 6,
            Unkeyed::Postbuild => 7,
        }
    }
}

/// How many bytes a quant24 geometry's decode reads: its 32-byte header at
/// `vb - 0x20` and every vertex, `(vcount - 1) * stride + 8`; `None` when
/// that names no vertex or overflows. Mirrors `decode_title_quant24_vb_read`.
const fn quant24_read(vcount: u32, stride: u64) -> Option<u64> {
    let stride = stride & 0x7FFF;
    let stride = if stride < 8 { 8 } else { stride };
    match (vcount as u64).checked_sub(1) {
        None => None,
        Some(last) => match last.checked_mul(stride) {
            None => None,
            Some(bytes) => match bytes.checked_add(8) {
                None => None,
                Some(vbytes) => vbytes.checked_add(0x20),
            },
        },
    }
}

/// What a meshlet index buffer's decode reads (`IndexFormat == 53`). The copy
/// decode builds it from its checked offsets
/// ([`decode_title_meshlet_ib_read`]); the read in place mirrors its
/// arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MeshletSpans {
    /// The header, the meshlet headers and the packed triangles decoded.
    used_end: u64,
    /// The vertex indices begin (`packed_tris + num_packed_tris * 4`), where
    /// the packed triangles not decoded end.
    vertex_indices: u64,
    /// Triangles decoded and meshlets named.
    tris: u32,
    meshlets: u32,
}

const fn meshlet_spans(icount: u32, w0: u32, w1: u32) -> Option<MeshletSpans> {
    let meshlets = (w0 & 0x1_FFFF) as u64;
    let packed = w1 as u64;
    let req = (icount / 3) as u64;
    let tris = if req < packed { req } else { packed };
    if meshlets == 0 || tris == 0 {
        return None;
    }
    // Both products fit u64 many times over (meshlets ≤ 0x1FFFF, packed ≤ u32::MAX).
    let packed_tris = 12 + meshlets * 16;
    Some(MeshletSpans {
        used_end: packed_tris + tris * 4,
        vertex_indices: packed_tris + packed * 4,
        tris: tris as u32,
        meshlets: meshlets as u32,
    })
}

/// The farthest vertex index the packed triangles reach: each names a meshlet
/// (`base_vi`, 17 bits) and a 7-bit local index. This is the scan the copy
/// decode ([`decode_title_meshlet_ib_read`]) and the rehydrate key share, so
/// the key and the decode it names cannot disagree about which vertex-index
/// bytes were read; the read in place repeats it over the title's mapping
/// ([`decode_title_meshlet_ib_in_place`]). `body` is `[0, used_end)` of the
/// buffer.
///
/// `const` so a sabotage fails this module's const assertions (the tests only
/// compile on a Windows host).
const fn meshlet_reach(body: &[u8], spans: MeshletSpans) -> u32 {
    let packed_at = spans.used_end as usize - spans.tris as usize * 4;
    let mut reach = 0u32;
    let mut t = 0usize;
    while t < spans.tris as usize {
        let packed = word_at(body, packed_at + t * 4);
        let meshlet_id = (packed >> 21) & 0x7FF;
        if meshlet_id < spans.meshlets {
            let at = 12 + meshlet_id as usize * 16;
            let base = ((word_at(body, at) << 2) & 0x1_0000) | (word_at(body, at + 4) & 0xFFFF);
            let mut max_loc = packed & 0x7F;
            let i1 = (packed >> 7) & 0x7F;
            let i2 = (packed >> 14) & 0x7F;
            if i1 > max_loc {
                max_loc = i1;
            }
            if i2 > max_loc {
                max_loc = i2;
            }
            let far = base + max_loc + 1;
            if far > reach {
                reach = far;
            }
        }
        t += 1;
    }
    reach
}

/// Whether the quant24 header's bias and scale are finite, as the decode
/// requires (else the geometry is given inactive).
fn quant24_header_sane(bytes: &[u8]) -> bool {
    [0, 1, 2, 4, 5, 6].into_iter().all(|i| f32::from_bits(word_at(bytes, i * 4)).is_finite())
}

/// Whether a rehydrate's build is one this cache can key: every geometry a
/// triangle geometry whose vertices and indices the build decodes from title
/// memory on the CPU at translation — the title's quant24 vertex buffer with
/// a meshlet index buffer, or the non-indexed form. A plain-format buffer is
/// read through a shadow copy whose bytes are not title memory's here, and a
/// transform or a procedural geometry reads its inputs the same way; those
/// would need a verification this key cannot make.
fn rehydrate_shape(b: &OwnedBuild) -> Result<(), Unkeyed> {
    if b.is_tlas || b.dest_va == 0 {
        return Err(Unkeyed::BadShape);
    }
    if !b.postbuild.is_empty() {
        return Err(Unkeyed::Postbuild);
    }
    if b.geometries.is_empty() {
        return Err(Unkeyed::BadShape);
    }
    // An update's answer is its source's, not a rebuild's.
    if b.flags & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32 != 0 {
        return Err(Unkeyed::BadShape);
    }
    for g in &b.geometries {
        let OwnedGeometry::Triangles {
            transform3x4,
            index_format,
            vertex_format,
            index_count,
            vertex_count,
            index_buffer,
            vertex_buffer,
            ..
        } = *g
        else {
            return Err(Unkeyed::Procedural);
        };
        if transform3x4 != 0 {
            return Err(Unkeyed::Transform);
        }
        if vertex_buffer == 0 || vertex_count == 0 {
            return Err(Unkeyed::BadShape);
        }
        if vertex_format != TITLE_QUANT24_VFMT {
            return Err(Unkeyed::PlainInput);
        }
        if index_format == TITLE_MESHLET_IFMT {
            if index_buffer == 0 || index_count < 3 {
                return Err(Unkeyed::BadShape);
            }
            // The meshlet header's own counts are checked when it is read.
        } else if index_format == 0
            && index_count == 0
            && pc_index_format(index_format) == DXGI_FORMAT_UNKNOWN
        {
            if (vertex_count / 3) * 3 < 3 {
                return Err(Unkeyed::BadShape);
            }
        } else {
            return Err(Unkeyed::PlainInput);
        }
    }
    Ok(())
}

/// One rehydrate's key and the material it is verified by: the build's
/// descriptor words (buffer addresses out, so a reload elsewhere matches)
/// followed by every byte of the title-memory spans the build reads, each
/// with its length.
struct RehydrateKeyed {
    hash: blake3::Hash,
    material: Vec<u8>,
}

/// What [`HwRtManager::rehydrate_attempt`] decided.
enum RehydrateAttempt {
    /// The kept structure was mapped at the request's address: no build.
    Served,
    /// Build it, then keep it under this material.
    Keyed(RehydrateKeyed),
    /// Not keyed (counted): build as before.
    Unkeyed,
}

/// The material of a rehydrate's build ([`rehydrate_shape`]'s forms): the
/// descriptor words followed by every byte of every span the build will
/// decode, length-prefixed. Split from the key so the re-read that verifies a
/// kept build pays only for the bytes it compares, not for a hash it would
/// discard.
fn rehydrate_material_bytes(b: &OwnedBuild) -> Result<Vec<u8>, Unkeyed> {
    if late_read() {
        return Err(Unkeyed::LateRead);
    }
    rehydrate_shape(b)?;
    // The same wait the decodes make (`LVINUX_HW_RT_DRAIN`), so the key reads
    // what they read.
    if drain_wanted() {
        drain_submitted_work();
    }
    /// Adds a piece's length and bytes to the material's running size, before
    /// the piece is read: a length the title's garbage names is refused here,
    /// not at the allocation.
    fn room(total: &mut u64, len: u64) -> Result<(), Unkeyed> {
        let after = total.saturating_add(8).saturating_add(len);
        if after > REHYDRATE_FULL_MATERIAL {
            return Err(Unkeyed::TooBig);
        }
        *total = after;
        Ok(())
    }
    let mut identity =
        Vec::with_capacity(REHYDRATE_MAGIC.len() + 16 + b.geometries.len().saturating_mul(32));
    identity.extend_from_slice(REHYDRATE_MAGIC);
    identity.extend_from_slice(&b.flags.to_le_bytes());
    identity.extend_from_slice(&b.num_descs.to_le_bytes());
    identity.extend_from_slice(&(b.geometries.len() as u32).to_le_bytes());
    let mut pieces: Vec<Vec<u8>> = Vec::with_capacity(b.geometries.len() * 3);
    let mut total = identity.len() as u64;
    for g in &b.geometries {
        // `rehydrate_shape` admitted this geometry: a triangle one with a
        // quant24 vertex buffer, no transform, and one of the two index forms.
        let OwnedGeometry::Triangles {
            flags,
            index_format,
            vertex_format,
            index_count,
            vertex_count,
            index_buffer,
            vertex_buffer,
            vertex_stride,
            ..
        } = *g
        else {
            return Err(Unkeyed::Procedural);
        };
        for word in [flags, vertex_format, index_format, vertex_count, index_count] {
            identity.extend_from_slice(&word.to_le_bytes());
        }
        identity.extend_from_slice(&vertex_stride.to_le_bytes());
        identity.push(u8::from(index_format == TITLE_MESHLET_IFMT));
        total = total.saturating_add(REHYDRATE_IDENTITY_GEOMETRY);
        if total > REHYDRATE_FULL_MATERIAL {
            return Err(Unkeyed::TooBig);
        }
        let vertices_len = quant24_read(vertex_count, vertex_stride).ok_or(Unkeyed::BadShape)?;
        let vb = vertex_buffer.checked_sub(0x20).ok_or(Unkeyed::BadShape)?;
        room(&mut total, vertices_len)?;
        let vertices = read_title(vb, usize::try_from(vertices_len).map_err(|_| Unkeyed::TooBig)?)
            .ok_or(Unkeyed::Unreadable)?;
        if !quant24_header_sane(&vertices) {
            return Err(Unkeyed::BadShape);
        }
        pieces.push(vertices);
        if index_format == TITLE_MESHLET_IFMT {
            let ib = index_buffer & !3;
            let head = read_title(ib, 12).ok_or(Unkeyed::Unreadable)?;
            let spans = meshlet_spans(index_count, word_at(&head, 0), word_at(&head, 4))
                .ok_or(Unkeyed::BadShape)?;
            room(&mut total, spans.used_end)?;
            // The decode requires every packed triangle readable, even those
            // it decodes no triangle of: ask the same, so a mesh it would
            // drop now is not served from a key taken when it was readable.
            if !title_readable(ib, spans.vertex_indices) {
                return Err(Unkeyed::Unreadable);
            }
            let body = read_title(ib, usize::try_from(spans.used_end).map_err(|_| Unkeyed::TooBig)?)
                .ok_or(Unkeyed::Unreadable)?;
            let reach = meshlet_reach(&body, spans);
            let vi_addr = ib.checked_add(spans.vertex_indices).ok_or(Unkeyed::BadShape)?;
            let vi_len = if reach == 0 { 2 } else { u64::from(reach) * 2 };
            room(&mut total, vi_len)?;
            let vi = read_title(vi_addr, usize::try_from(vi_len).map_err(|_| Unkeyed::TooBig)?)
                .ok_or(Unkeyed::Unreadable)?;
            pieces.push(body);
            pieces.push(vi);
        }
    }
    let mut material = identity;
    for piece in &pieces {
        material.extend_from_slice(&(piece.len() as u64).to_le_bytes());
        material.extend_from_slice(piece);
    }
    // `room` counted every piece and the loop above counted every identity
    // word: the bound's total must be the material's length, no byte missed.
    debug_assert_eq!(material.len() as u64, total, "the material's bound counts every byte appended");
    Ok(material)
}

/// The key of a rehydrate's build: its material
/// ([`rehydrate_material_bytes`]) hashed with blake3. Only the first read, the
/// one that may be kept, takes the hash; the re-read compares bytes.
fn rehydrate_material(b: &OwnedBuild) -> Result<RehydrateKeyed, Unkeyed> {
    let material = rehydrate_material_bytes(b)?;
    Ok(RehydrateKeyed { hash: blake3::hash(&material), material })
}

/// One kept rehydrate: the material it was verified by and the host structure
/// it built.
struct RehydrateKept<E> {
    material: Vec<u8>,
    kept: E,
    /// Material bytes plus the structure's buffer.
    weight: u64,
    /// The cache's use number when it was last served or stored.
    used: u64,
}

/// What [`RehydrateCache::look`] found.
enum RehydrateLook<E> {
    /// The same key and byte-for-byte the same material.
    Hit(E),
    /// The same 256-bit key, a material that is not the same bytes: a blake3
    /// collision, or a bug (title bytes rewritten under a key change the key
    /// and are a [`RehydrateLook::Miss`]). The entry is stale and the build
    /// replaces it.
    OtherInputs,
    /// No entry.
    Miss,
}

/// The rehydrate cache, independent of D3D12 so its rules are tested without
/// a device: a material's blake3 key to what it built, bounded by `cap` in
/// material plus kept-structure bytes, least recently used first out.
struct RehydrateCache<E> {
    by_key: HashMap<blake3::Hash, RehydrateKept<E>>,
    bytes: u64,
    used: u64,
    cap: u64,
}

impl<E> RehydrateCache<E> {
    fn new(cap: u64) -> Self {
        RehydrateCache { by_key: HashMap::new(), bytes: 0, used: 0, cap }
    }

    /// The kept structure for `hash` when its material is byte-for-byte
    /// `material`. A key that matches with other bytes is never a hit.
    fn look(&mut self, hash: &blake3::Hash, material: &[u8]) -> RehydrateLook<E>
    where
        E: Clone,
    {
        self.used = self.used.wrapping_add(1);
        let used = self.used;
        let Some(entry) = self.by_key.get_mut(hash) else {
            return RehydrateLook::Miss;
        };
        if !material_same(&entry.material, material) {
            return RehydrateLook::OtherInputs;
        }
        entry.used = used;
        RehydrateLook::Hit(entry.kept.clone())
    }

    /// Keeps `kept` under `hash`, replacing what was there, and gives back
    /// what went past the bound (the caller drops them outside this cache's
    /// lock). `evicted` counts the entries the bound, rather than the
    /// replacement, removed. A single entry heavier than the bound is not
    /// kept.
    fn store(
        &mut self,
        hash: blake3::Hash,
        material: Vec<u8>,
        kept: E,
        kept_bytes: u64,
        evicted: &mut usize,
    ) -> Vec<E> {
        let weight = material.len() as u64 + kept_bytes;
        if weight > self.cap {
            return Vec::new();
        }
        self.used = self.used.wrapping_add(1);
        let mut gone = Vec::new();
        if let Some(old) = self.by_key.insert(hash, RehydrateKept { material, kept, weight, used: self.used }) {
            self.bytes -= old.weight;
            gone.push(old.kept);
        }
        self.bytes += weight;
        while self.bytes > self.cap {
            let oldest = self.by_key.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| *k);
            match oldest {
                Some(oldest) => {
                    if let Some(old) = self.by_key.remove(&oldest) {
                        self.bytes -= old.weight;
                        gone.push(old.kept);
                        *evicted += 1;
                    }
                }
                None => break,
            }
        }
        gone
    }

    /// Entries and bytes kept now.
    fn kept(&self) -> (usize, u64) {
        (self.by_key.len(), self.bytes)
    }
}

/// The kept rehydrates. Lock order: taken alone, holding no other table of
/// this module's.
static REHYDRATE_CACHE: Mutex<Option<RehydrateCache<Arc<HostAs>>>> = Mutex::new(None);

fn rehydrate_cache() -> std::sync::MutexGuard<'static, Option<RehydrateCache<Arc<HostAs>>>> {
    REHYDRATE_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The rehydrate cache's counters (`report_line`): 0 rehydrates keyed
/// (materials hashed), 1-8 why a rehydrate was not keyed ([`Unkeyed::index`]),
/// 9 verified hits served, 10 the same 256-bit key with other bytes (a blake3
/// collision, or a bug — a title rewrite changes the key and is a miss; must
/// be 0), 11 misses, 12 kept, 13 evicted, 14 structure bytes served, 15
/// material bytes read (the key, hashed, and its re-read, only compared), 16
/// a kept build not sent yet when it was asked for, 17 a material that
/// changed between the key's read and the read after the decode, or could not
/// be re-read (not kept).
const RH_SLOTS: usize = 18;
static RH: [AtomicU64; RH_SLOTS] = [const { AtomicU64::new(0) }; RH_SLOTS];
const RH_KEYED: usize = 0;
const RH_UNKEYED: usize = 1;
const RH_HITS: usize = 9;
const RH_MISMATCH: usize = 10;
const RH_MISS: usize = 11;
const RH_KEPT: usize = 12;
const RH_EVICTED: usize = 13;
const RH_HIT_BYTES: usize = 14;
const RH_READ_BYTES: usize = 15;
const RH_UNSENT: usize = 16;
const RH_CHANGED: usize = 17;

/// Keeps the structure a rehydrate just built, under its material, bounded
/// ([`REHYDRATE_FULL_BYTES`]). Called as the list is submitted, so a build a
/// list that is never submitted recorded is never served.
fn rehydrate_keep(keyed: RehydrateKeyed, kept: &Arc<HostAs>) {
    let weight = keyed.material.len() as u64 + kept.size;
    if weight > REHYDRATE_FULL_BYTES {
        RH[RH_UNKEYED + Unkeyed::TooBig.index()].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut evicted = 0usize;
    let gone = {
        let mut cache = rehydrate_cache();
        let cache = cache.get_or_insert_with(|| RehydrateCache::new(REHYDRATE_FULL_BYTES));
        cache.store(keyed.hash, keyed.material, kept.clone(), kept.size, &mut evicted)
    };
    RH[RH_KEPT].fetch_add(1, Ordering::Relaxed);
    if evicted > 0 {
        RH[RH_EVICTED].fetch_add(evicted as u64, Ordering::Relaxed);
    }
    drop(gone);
}

/// The host D3D12 device's DXR raytracing tier, with the query's failure kept
/// apart from its answer: `None` when `CheckFeatureSupport` itself failed.
/// A failed query is transient (a device on its way out, a driver not done
/// starting), so [`manager`] retries it rather than reading it as the card's
/// verdict; a successful answer below tier 1.1 is the only one cached.
fn queried_tier(device: &ID3D12Device) -> Option<D3D12_RAYTRACING_TIER> {
    let mut opts5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: plain CheckFeatureSupport query for OPTIONS5.
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut opts5).cast(),
            size_of_val(&opts5) as u32,
        )
    }
    .is_ok();
    ok.then_some(opts5.RaytracingTier)
}

/// Queries the host D3D12 device's DXR raytracing tier; a failed query reads
/// as no tier, for callers with no retry of their own.
pub(crate) fn raytracing_tier(device: &ID3D12Device) -> D3D12_RAYTRACING_TIER {
    queried_tier(device).unwrap_or(D3D12_RAYTRACING_TIER_NOT_SUPPORTED)
}

/// Whether hardware RT is both requested and active on the host GPU.
pub(crate) fn active() -> bool {
    requested() && manager().is_some()
}

// ---------------------------------------------------------------------------
// Xbox GDK / D3D12 DXR ABI structs (verified against XboxBvhBuilder.dll)
// ---------------------------------------------------------------------------

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XboxBuildInputs {
    /// 0 = TOP_LEVEL, 1 = BOTTOM_LEVEL.
    pub kind: u32,
    pub flags: u32,
    pub num_descs: u32,
    /// 0 = ARRAY, 1 = ARRAY_OF_POINTERS.
    pub descs_layout: u32,
    /// `InstanceDescs` (GPU VA) for TLAS, or `pGeometryDescs` / `ppGeometryDescs` for BLAS.
    pub descs: u64,
}
const _: () = assert!(size_of::<XboxBuildInputs>() == 0x18);

/// `D3D12_RAYTRACING_GEOMETRY_DESC` (56 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XboxGeometryDesc {
    /// 0 = TRIANGLES, 1 = PROCEDURAL_PRIMITIVE_AABBS.
    pub kind: u32,
    pub flags: u32,
    /// Triangles or AABBs payload (48 bytes).
    pub data: [u64; 6],
}
const _: () = assert!(size_of::<XboxGeometryDesc>() == 0x38);

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XboxBuildDesc {
    pub dest_va: u64,
    pub inputs: XboxBuildInputs,
    pub source_va: u64,
    pub scratch_va: u64,
}
const _: () = assert!(size_of::<XboxBuildDesc>() == 0x30);

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XboxPostbuildDesc {
    pub dest_buffer: u64,
    pub info_type: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<XboxPostbuildDesc>() == 0x10);

/// `D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2` (80 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XboxBatchedBuildDesc2 {
    pub desc: XboxBuildDesc,
    pub num_postbuild_info_descs: u32,
    pub _pad: u32,
    pub postbuild_info_descs: *const XboxPostbuildDesc,
    pub stream_desc: [u64; 2],
}
const _: () = assert!(size_of::<XboxBatchedBuildDesc2>() == 0x50);

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XboxPrebuildInfo {
    pub result_data_max_size: u64,
    pub scratch_data_size: u64,
    pub update_scratch_data_size: u64,
}
const _: () = assert!(size_of::<XboxPrebuildInfo>() == 0x18);

// ---------------------------------------------------------------------------
// Owned recording ops (safe across `LVINUX_THIN=1` worker threads)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) enum OwnedGeometry {
    Triangles {
        flags: u32,
        transform3x4: u64,
        index_format: u32,
        vertex_format: u32,
        index_count: u32,
        vertex_count: u32,
        index_buffer: u64,
        vertex_buffer: u64,
        vertex_stride: u64,
    },
    Aabbs {
        flags: u32,
        count: u64,
        start_address: u64,
        stride: u64,
    },
}

#[derive(Clone)]
pub(crate) struct OwnedBuild {
    pub dest_va: u64,
    pub source_va: u64,
    pub is_tlas: bool,
    pub is_rehydrate: bool,
    pub flags: u32,
    pub num_descs: u32,
    pub instance_descs_va: u64,
    pub geometries: Vec<OwnedGeometry>,
    pub postbuild: Vec<(u64, u32)>,
}

pub(crate) enum HwRtOp {
    Build(Vec<OwnedBuild>),
    Copy { dest: u64, src: u64, mode: u32 },
}

/// A title count of descriptors, capped at [`SANITIZE_MOST`] as the
/// sanitising copies cap their vertex and triangle counts, and at the pages
/// readable at the array (its address `addr`, elements of `bytes_each`
/// bytes): a corrupt count must neither size a host allocation of gigabytes
/// nor walk the title's array past the heap it lives in — and the count
/// alone cannot know where the array ends, while a page that cannot be read
/// can ([`readable_len`]). A clamp is counted and logged (the first eight,
/// then every power of two), never an abort: the title's own DLL trusts its
/// callers, and what lies past the bound is not built either way. `what`
/// names the array in the warning.
fn capped_count(count: u32, addr: u64, bytes_each: usize, what: &'static str) -> usize {
    let want = count as usize;
    let bytes_each = bytes_each.max(1);
    // One entry past the module's own bound is the most asked about: a
    // corrupt count into a big mapped heap would otherwise walk every page
    // of it here, and one past the bound is what lets the clamp be tested.
    let probe = (count.min(SANITIZE_MOST.saturating_add(1)) as u64).saturating_mul(bytes_each as u64);
    let readable = (readable_len(addr, probe) / bytes_each as u64) as usize;
    let n = want.min(readable).min(SANITIZE_MOST as usize);
    if n != want {
        static CLAMPED: AtomicU64 = AtomicU64::new(0);
        let k = CLAMPED.fetch_add(1, Ordering::Relaxed) + 1;
        if k <= 8 || k.is_power_of_two() {
            tracing::warn!(
                asked = count,
                readable,
                most = SANITIZE_MOST,
                what,
                "hardware RT: a title descriptor count is past the module's bound; clamped"
            );
        }
    }
    n
}

/// Converts a slice of `XboxGeometryDesc` (array or array-of-pointers) into
/// owned geometry descriptions.
///
/// # Safety
/// `inputs` must point to valid geometry descriptors for `inputs.num_descs`.
unsafe fn read_geometries(inputs: &XboxBuildInputs) -> Vec<OwnedGeometry> {
    if inputs.kind != 1 || inputs.num_descs == 0 || inputs.descs == 0 {
        return Vec::new();
    }
    let bytes_each =
        if inputs.descs_layout == 1 { size_of::<*const XboxGeometryDesc>() } else { size_of::<XboxGeometryDesc>() };
    let n = capped_count(inputs.num_descs, inputs.descs, bytes_each, "geometry descriptors");
    let mut out = Vec::with_capacity(n);
    // A null pointer keeps its place (`GeometryIndex`): it becomes an
    // inactive geometry of the kind of the others, given at the end.
    let mut nulls = Vec::new();
    for i in 0..n {
        let g = if inputs.descs_layout == 1 {
            // SAFETY: ARRAY_OF_POINTERS layout; the pointer at `i` is valid under this function's `# Safety` contract.
            let ptr = unsafe { *(inputs.descs as *const *const XboxGeometryDesc).add(i) };
            if ptr.is_null() {
                nulls.push(out.len());
                out.push(OwnedGeometry::Triangles {
                    flags: 0,
                    transform3x4: 0,
                    index_format: 0,
                    vertex_format: 0,
                    index_count: 0,
                    vertex_count: 0,
                    index_buffer: 0,
                    vertex_buffer: 0,
                    vertex_stride: 0,
                });
                continue;
            }
            // SAFETY: non-null geometry descriptor pointer, valid under this function's `# Safety` contract.
            unsafe { ptr.read_unaligned() }
        } else {
            // SAFETY: contiguous ARRAY layout; the descriptor at `i` is valid under this function's `# Safety` contract.
            unsafe { (inputs.descs as *const XboxGeometryDesc).add(i).read_unaligned() }
        };
        if g.kind == 0 {
            let transform3x4 = g.data[0];
            let index_format = g.data[1] as u32;
            let vertex_format = (g.data[1] >> 32) as u32;
            let index_count = g.data[2] as u32;
            let vertex_count = (g.data[2] >> 32) as u32;
            let index_buffer = g.data[3];
            let vertex_buffer = g.data[4];
            let vertex_stride = g.data[5];
            out.push(OwnedGeometry::Triangles {
                flags: g.flags & 0x3,
                transform3x4,
                index_format,
                vertex_format,
                index_count,
                vertex_count,
                index_buffer,
                vertex_buffer,
                vertex_stride,
            });
        } else {
            out.push(OwnedGeometry::Aabbs {
                flags: g.flags & 0x3,
                count: g.data[0],
                start_address: g.data[1],
                stride: g.data[2],
            });
        }
    }
    if out.iter().any(|g| matches!(g, OwnedGeometry::Aabbs { .. })) {
        for i in nulls {
            out[i] = OwnedGeometry::Aabbs { flags: 0, count: 0, start_address: 0, stride: 0 };
        }
    }
    out
}

/// Masks console build flags to PC-valid `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS`.
fn pc_build_flags(flags: u32, want_compaction: bool) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS {
    // PC bits: ALLOW_UPDATE(0x1) | ALLOW_COMPACTION(0x2) | PREFER_FAST_TRACE(0x4)
    //        | PREFER_FAST_BUILD(0x8) | MINIMIZE_MEMORY(0x10) | PERFORM_UPDATE(0x20)
    let mut f = flags & 0x3F;
    if want_compaction {
        f |= D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
    }
    // D3D12 forbids both PREFER_FAST_TRACE and PREFER_FAST_BUILD together.
    if (f & 0x4) != 0 && (f & 0x8) != 0 {
        f &= !0x8;
    }
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(f as i32)
}

// Console build bits (`D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS`).
const ALLOW_UPDATE_BIT: u32 = 0x1;
const PREFER_FAST_TRACE_BIT: u32 = 0x4;
const PREFER_FAST_BUILD_BIT: u32 = 0x8;
const PERFORM_UPDATE_BIT: u32 = 0x20;

/// The title's `flags` under `mode` for a structure of level `top`: every
/// bit is the title's except that `PREFER_FAST_TRACE` takes
/// `PREFER_FAST_BUILD`'s place (D3D12 forbids both) where the mode covers
/// the build. Mode `1` covers top levels and bottom levels built without
/// `ALLOW_UPDATE` — a structure that can be refitted wants build speed —
/// `all` covers every build. An update keeps the flags of the build it
/// updates: the caller passes those, never the update request's, because a
/// refit's flags are only valid against its source.
fn fast_trace_flags(mode: FastTrace, top: bool, flags: u32) -> u32 {
    let covered = match mode {
        FastTrace::Off | FastTrace::Report => false,
        FastTrace::Mode1 => top || flags & ALLOW_UPDATE_BIT == 0,
        FastTrace::All => true,
    };
    if covered {
        (flags & !PREFER_FAST_BUILD_BIT) | PREFER_FAST_TRACE_BIT
    } else {
        flags
    }
}

/// Whether `mode` replaces this build's flags. An update keeps its build's,
/// so it is never a change (and [`rt_built`]'s changed count stays 0 for
/// it).
fn rt_flags_changed(mode: FastTrace, top: bool, flags: u32, update: bool) -> bool {
    !update && fast_trace_flags(mode, top, flags) != flags
}

/// [`pc_build_flags`] with the `LVINUX_RT_FAST_TRACE` replacement applied
/// first: the prebuild and the build of one structure get the same flags,
/// or the size the title is told disagrees with the build that follows
/// ([`prebuild_info`]).
fn pc_build_flags_at(
    top: bool,
    flags: u32,
    want_compaction: bool,
) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS {
    pc_build_flags(fast_trace_flags(fast_trace(), top, flags), want_compaction)
}

/// Builds by kind since the last line, for `LVINUX_RT_FAST_TRACE`
/// ([`rt_build_kind`]): top full, top update, bottom full refittable, bottom
/// full never refitted, bottom update.
static FT_BUILDS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Of those, the builds whose flags the switch replaces.
static FT_CHANGED: AtomicU64 = AtomicU64::new(0);
/// The first 16 `(level, title flags)` pairs built, each logged once: whether
/// any build asks `PREFER_FAST_BUILD` at all is a property of the title.
static FT_SEEN: Mutex<Vec<(bool, u32)>> = Mutex::new(Vec::new());

/// `LVINUX_RT_FAST_TRACE`'s kind of a build, gimmzy/larp's mapping
/// (`renderfast.rs:196-215`): `(top, update)` and whether the title allowed
/// an update on this structure. The two bottom-full kinds are refittable
/// (`ALLOW_UPDATE`) and never refitted.
fn rt_build_kind(top: bool, update: bool, allow_update: bool) -> usize {
    match (top, update, allow_update) {
        (true, false, _) => 0,
        (true, true, _) => 1,
        (false, false, true) => 2,
        (false, false, false) => 3,
        (false, true, _) => 4,
    }
}

/// Counts a build the title asked for; `update` when it writes into an
/// existing structure (`PERFORM_UPDATE`, or a build that replaces one
/// requested). Nothing is counted while the switch is off.
fn rt_built(top: bool, flags: u32, update: bool) {
    let mode = fast_trace();
    if mode == FastTrace::Off {
        return;
    }
    FT_BUILDS[rt_build_kind(top, update, flags & ALLOW_UPDATE_BIT != 0)]
        .fetch_add(1, Ordering::Relaxed);
    if rt_flags_changed(mode, top, flags, update) {
        FT_CHANGED.fetch_add(1, Ordering::Relaxed);
    }
    let mut seen = FT_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 16 && !seen.contains(&(top, flags)) {
        seen.push((top, flags));
        let built = if mode == FastTrace::Report { flags } else { fast_trace_flags(mode, top, flags) };
        tracing::info!(
            "hwrt: {} {} with the title's flags {flags:#x}, built with {built:#x}{} (LVINUX_RT_FAST_TRACE, \
             first 16)",
            if top { "top level" } else { "bottom level" },
            if update { "update" } else { "build" },
            if built != flags { ", changed" } else { "" },
        );
    }
}

/// The title builder's own geometry formats (worked out from
/// `XboxBvhBuilder.dll::LoadTriangles`):
/// - `IndexFormat == 53` (`DXGI_FORMAT_R16_TYPELESS`): meshlet-compressed index buffer.
/// - `VertexFormat == 16` (`DXGI_FORMAT_R32G32_FLOAT`): 24-24-16 quantized 3D
///   positions (8 bytes/vertex) with a 32-byte `(bias.xyz, swizzle, scale.xyz)`
///   header at `VertexBuffer.StartAddress - 0x20`.
const TITLE_MESHLET_IFMT: u32 = 53;
const TITLE_QUANT24_VFMT: u32 = 16;

fn pc_vertex_format(console_fmt: u32) -> DXGI_FORMAT {
    match crate::resource::pc_format(console_fmt) {
        // D3D12 DXR forbids 4-component float32 and typeless vertex formats;
        // XYZ layout is identical to R32G32B32_FLOAT (and XY to R32G32_FLOAT)
        // with the original stride. the title's quant24 (16) is decoded to float3.
        1 | 2 | 5 | TITLE_QUANT24_VFMT => DXGI_FORMAT_R32G32B32_FLOAT,
        15 => DXGI_FORMAT_R32G32_FLOAT,
        f => DXGI_FORMAT(f as i32),
    }
}

/// Returns the required byte alignment for a DXR 1.1 supported `VertexFormat`,
/// or `None` if `fmt` is not a valid DXR triangle vertex format.
fn dxr_vertex_align(fmt: DXGI_FORMAT) -> Option<u64> {
    match fmt {
        DXGI_FORMAT_R32G32B32_FLOAT
        | DXGI_FORMAT_R32G32_FLOAT
        | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R16G16_FLOAT
        | DXGI_FORMAT_R16G16B16A16_SNORM
        | DXGI_FORMAT_R16G16_SNORM
        | DXGI_FORMAT_R16G16B16A16_UNORM
        | DXGI_FORMAT_R16G16_UNORM => Some(2),
        DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8_UNORM
        | DXGI_FORMAT_R8G8B8A8_SNORM
        | DXGI_FORMAT_R8G8_SNORM => Some(1),
        _ => None,
    }
}

fn pc_index_format(console_fmt: u32) -> DXGI_FORMAT {
    match crate::resource::pc_format(console_fmt) {
        0 => DXGI_FORMAT_UNKNOWN,
        39 | 42 => DXGI_FORMAT_R32_UINT,
        TITLE_MESHLET_IFMT | 57 => DXGI_FORMAT_R16_UINT,
        other => DXGI_FORMAT(other as i32),
    }
}

fn format_bytes(fmt: DXGI_FORMAT) -> u64 {
    crate::resource::element(fmt.0 as u32).map_or(12, |(b, _)| b)
}

/// Returns how many contiguous CPU-readable bytes exist starting at `addr`
/// (capped at `max_bytes`), to the start of the first page that cannot be read.
///
/// Each page of 4 KiB is read one byte of, with a copy that fails instead of
/// faulting ([`crate::safecopy`]; the kernel's read with `LVINUX_SAFE_COPY=0`).
/// It asked `VirtualQuery`, which walks the page tables to the end of the
/// region under the process's address-space lock: in the title's big pools,
/// structure rehydrates kept two title threads in it for whole seconds, and the
/// submitting thread's write-watch asking waited for that lock behind them
/// (`WrPushLock`, readied from `MiUnlockVadShared`; xperf, RTX 4080, 3 Dec 2026).
fn readable_len(addr: u64, max_bytes: u64) -> u64 {
    fn page_readable(at: u64) -> bool {
        let mut byte = 0u8;
        if crate::safecopy::on() {
            // SAFETY: the destination is our byte; an unreadable source page
            // fails the copy.
            return unsafe { crate::safecopy::copy(&mut byte, at as *const u8, 1) };
        }
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: the kernel checks the source and writes only our byte.
        unsafe {
            ReadProcessMemory(GetCurrentProcess(), at as _, (&raw mut byte).cast(), 1, std::ptr::null_mut()) != 0
        }
    }

    if addr == 0 || max_bytes == 0 {
        return 0;
    }
    // Views the runtime keeps in its books alone (`LVINUX_SOFT_VIEWS`) are
    // placeholders to Windows until something touches them: make them
    // mappings of the host's before asking about the pages, as every touch
    // the fault handler does not see must (`watch::materialize`). Without
    // this nearly every the title's quant24 VB and meshlet IB read as not there
    // and the ray-tracing scene had 7 meshes instead of ~950 (nvrt-1).
    // A range past the end of all addresses (the title's garbage, such as all ones) is not there.
    let Some(end) = addr.checked_add(max_bytes) else { return 0 };
    crate::watch::materialize(addr as usize, max_bytes as usize);
    let mut page = addr;
    while page < end {
        if !page_readable(page) {
            return page - addr;
        }
        page = (page | 0xFFF).saturating_add(1);
    }
    max_bytes
}

fn title_readable(addr: u64, len: u64) -> bool {
    len > 0 && readable_len(addr, len) >= len
}

/// `LVINUX_HW_RT_SOFT_READS` (off by default here; on unless `0` upstream, in
/// Darner and Longroad): the title memory the BLAS inputs come from
/// (transforms, quant24 vertices, meshlet and plain indices) is copied out as
/// the GPU side reads title memory ([`read_title`]), not read in place after
/// [`title_readable`], which makes every view the runtime keeps in its books
/// alone (`LVINUX_SOFT_VIEWS`) a mapping of the host's first
/// ([`readable_len`]'s [`crate::watch::materialize`]): 1,584-4,490 such
/// mappings every 10 s while the world streams in with RT on ("asked for by
/// the GPU side", foldprof-on, 2026-12-03), none with RT off. Darner measured
/// driving with RT at 12.5-17.5 fps before, 20-35 after (RTX 5090). The same
/// bytes are read: where a copy cannot be made, the old path.
fn soft_reads() -> bool {
    crate::asked_for!("LVINUX_HW_RT_SOFT_READS")
}

/// `len` bytes of title memory at `addr`, read as the GPU side reads it
/// ([`crate::host::read_into`]: views in the runtime's books alone from their
/// pages, no view of the host's made); `None` if a page is not there.
fn read_title(addr: u64, len: usize) -> Option<Vec<u8>> {
    if addr == 0 || len == 0 {
        return None;
    }
    // The length is the title's: one from garbage would abort on the
    // allocation, where the read in place only probes pages. Refuse it, as a
    // copy that cannot be made, and fall back.
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    crate::host::read_into(addr as *const u8, &mut bytes).then_some(bytes)
}

/// The little-endian `u32` at byte `at` of `b`. `const` so the key's meshlet
/// scan can be pinned by this module's const assertions.
#[inline]
const fn word_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The `N` bytes of title memory at `addr` as title memory holds them now
/// ([`crate::host::read_into`]: a view the runtime keeps in its books alone
/// is read there, no view of the host's made), `None` if they are not all
/// there.
fn title_bytes_fixed<const N: usize>(addr: u64) -> Option<[u8; N]> {
    if addr == 0 {
        return None;
    }
    let mut out = [0u8; N];
    crate::host::read_into(addr as *const u8, &mut out).then_some(out)
}

/// The most of title memory one stamp copies out: a header that is not one
/// asks for more than any meshlet buffer has.
const MAX_TITLE_READ: u64 = 256 << 20;

/// The most a stamp's scratch buffer keeps between uses.
const STAMP_SCRATCH_KEEP: usize = 4 << 20;

thread_local! {
    /// The copy a stamp is taken over ([`with_title_scratch`]): kept between
    /// stamps unless it grew past [`STAMP_SCRATCH_KEEP`].
    static STAMP_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The `len` bytes of title memory at `addr` as they are now, handed to `f`
/// ([`crate::host::read_into`] into a thread-local scratch buffer, so a
/// recheck every 16 frames does not allocate); `None` if they are not all
/// there.
fn with_title_scratch<R>(addr: u64, len: u64, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    if addr == 0 || len == 0 || len > MAX_TITLE_READ {
        return None;
    }
    let n = usize::try_from(len).ok()?;
    STAMP_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        if buf.len() < n {
            buf.resize(n, 0);
        }
        let read = crate::host::read_into(addr as *const u8, &mut buf[..n]);
        let out = read.then(|| f(&buf[..n]));
        if buf.capacity() > STAMP_SCRATCH_KEEP {
            buf.clear();
            buf.shrink_to(STAMP_SCRATCH_KEEP);
        }
        out
    })
}

/// A 64-bit stamp of bytes, fed in pieces: the same for the same bytes
/// however they are split. Not for an adversary; to tell whether title
/// memory still holds what a decode read ([`meshlet_stamp`]).
fn stamp_of<'a>(pieces: impl IntoIterator<Item = &'a [u8]>) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    let mut state: u64 = 0x243F_6A88_85A3_08D3;
    let mut total: u64 = 0;
    let mut tail = [0u8; 8];
    let mut tail_len = 0usize;
    let mut mix = |w: u64| {
        state ^= w.wrapping_mul(P2);
        state = state.rotate_left(31).wrapping_mul(P1);
    };
    for mut p in pieces {
        total = total.wrapping_add(p.len() as u64);
        if tail_len > 0 {
            let need = 8 - tail_len;
            if p.len() < need {
                tail[tail_len..tail_len + p.len()].copy_from_slice(p);
                tail_len += p.len();
                continue;
            }
            tail[tail_len..8].copy_from_slice(&p[..need]);
            mix(u64::from_le_bytes(tail));
            tail_len = 0;
            p = &p[need..];
        }
        for c in p.chunks_exact(8) {
            let word: [u8; 8] = c.try_into().expect("a chunk of 8");
            mix(u64::from_le_bytes(word));
        }
        let rem = p.chunks_exact(8).remainder();
        if !rem.is_empty() {
            tail[..rem.len()].copy_from_slice(rem);
            tail_len = rem.len();
        }
    }
    if tail_len > 0 {
        tail[tail_len..].fill(0);
        mix(u64::from_le_bytes(tail));
    }
    state ^= total.wrapping_mul(P3);
    state ^= state >> 33;
    state = state.wrapping_mul(P2);
    state ^= state >> 29;
    state = state.wrapping_mul(P3);
    state ^ (state >> 32)
}

/// The stamp ([`stamp_of`]) of the `len` bytes title memory holds now from
/// `ib_va & !3` on, `None` if they are not all there.
fn meshlet_stamp(ib_va: u64, len: u64) -> Option<u64> {
    with_title_scratch(ib_va & !3, len, |bytes| stamp_of([bytes]))
}

/// `LVINUX_HW_RT_MESHLET_CHECK` (on unless `0`; from VIctory-SandBar
/// d8c4d262): a decoded meshlet index buffer found in the cache
/// ([`HwRtManager::cached_meshlet_ib`]) is used only while title memory
/// still holds the bytes it was decoded from (their stamp, looked at once a
/// frame), else decoded again in its place; and the stamp is part of a
/// refit's topology ([`refit_topology`]), so a buffer the title wrote anew
/// at the same address is built, not refitted from the old triangles. The
/// cache is keyed by address and was let go only when title memory was
/// unmapped, never when the title's own allocators gave the address to
/// another mesh or wrote the buffer again. `=0`: as before. Counted
/// ([`MESHLET_LOOKS`]).
fn meshlet_check() -> bool {
    crate::toggled!("LVINUX_HW_RT_MESHLET_CHECK")
}

/// Full-buffer meshlet recheck cadence (frames): the 16-byte header is
/// verified every frame, and a full-buffer stamp check runs every
/// `MESHLET_FULL_RECHECK_FRAMES` frames (or every frame when
/// `LVINUX_HW_RT_MESHLET_CHECK=always`). 64 is ReTerry's shipped default
/// (v0.9.0 `6161d06`, `hwrt.rs:788`; `cf00bba` moved it from 16). With the
/// BLAS keep window at 120 frames ([`BLAS_KEEP_FRAMES`]) a structure kept
/// because an instance names it is fully revalidated at least once before it
/// can be evicted (120 / 64 = 1.875: one or two checks depending on where the
/// window starts), while the every-frame header check still catches a reused
/// address immediately. Full stamp checks fall 4x, and each reads every byte
/// the decode read.
const MESHLET_FULL_RECHECK_FRAMES: u64 = 64;

fn meshlet_check_always() -> bool {
    static ALWAYS: OnceLock<bool> = OnceLock::new();
    *ALWAYS.get_or_init(|| {
        std::env::var("LVINUX_HW_RT_MESHLET_CHECK")
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("always"))
    })
}

/// Since the start, decodes found in the cache with [`meshlet_check`]:
/// trusted (title memory looked at earlier in the frame), found the same,
/// found changed (refused and decoded again). The same refusal is the
/// dedicated `SANITY` 8 counter ([`meshlet_entry_counted`]), which the
/// report line prints as "meshlet IB revalidations refused".
static MESHLET_LOOKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether a decode found in the cache still matches title memory: its
/// 16-byte header must, every frame; and when the full check is due, the
/// stamp of every byte the decode read must too. `now`/`now_stamp` are what
/// title memory holds now; a header that cannot be read is a mismatch.
fn meshlet_entry_still(
    head16: &[u8; 16],
    now: Option<[u8; 16]>,
    need_full: bool,
    now_stamp: Option<u64>,
    stamp: u64,
) -> bool {
    now == Some(*head16) && (!need_full || now_stamp == Some(stamp))
}

/// [`meshlet_entry_still`], counting ([`SANITY`] 8) a refusal: a cached
/// decode that failed the header/stamp revalidation and is decoded again in
/// its place (the evidence for stale decodes).
fn meshlet_entry_counted(
    head16: &[u8; 16],
    now: Option<[u8; 16]>,
    need_full: bool,
    now_stamp: Option<u64>,
    stamp: u64,
) -> bool {
    let still = meshlet_entry_still(head16, now, need_full, now_stamp, stamp);
    if !still {
        SANITY[8].fetch_add(1, Ordering::Relaxed);
    }
    still
}

/// `LVINUX_HW_RT_TX_MISSING_OUT` (on unless `0`; from VIctory-SandBar
/// 18f73068): a geometry whose transform could be read neither when the
/// title asked nor through a copy on the card is given inactive in its
/// place; before it was built with no transform, the identity, at the origin
/// of its BLAS instead of where the title put it. Counted ([`SANITY`] 7).
fn tx_missing_out() -> bool {
    crate::toggled!("LVINUX_HW_RT_TX_MISSING_OUT")
}

/// What a geometry whose transform could not be read is given under
/// [`tx_missing_out`]: `None` (inactive in its place) when the switch is on,
/// else D3D12's identity transform (`0`).
fn missing_transform_out(out: bool) -> Option<u64> {
    (!out).then_some(0)
}

/// What a geometry is given for its transform: the transform the read gave,
/// unchanged, or [`missing_transform_out`] when it could not be read. A
/// readable transform is never dropped by the switch.
fn transform_out(read: Option<u64>, out: bool) -> Option<u64> {
    read.or_else(|| missing_transform_out(out))
}

/// The topology a refit must find the same ([`GeomKey`]): the title's index
/// buffer, and for a decoded meshlet buffer the stamp of the bytes decoded
/// XORed in (`content`, `0` without [`meshlet_check`]). A meshlet buffer the
/// title wrote anew at the same address is another topology: built again,
/// not refitted.
fn refit_topology(indexed: bool, index_buffer: u64, content: u64) -> u64 {
    if indexed { index_buffer ^ content } else { 0 }
}

/// [`refit_topology`] of a meshlet buffer whose stamp arrives with the
/// list's submission ([`LateFill`]): `None` when the fill gave no stamp
/// (unreadable, or too large a span), which forces a build rather than
/// trusting a stale address.
fn late_topology(index_buffer: u64, content: u64) -> Option<u64> {
    (content != 0).then(|| refit_topology(true, index_buffer, content))
}

/// How the BLAS inputs were read since the start: by copies, in place
/// (switch off or a copy refused), for the report line.
static SOFT_READ_STATS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn soft_read_noted(copied: bool) {
    SOFT_READ_STATS[usize::from(!copied)].fetch_add(1, Ordering::Relaxed);
}

/// The largest of the `count` indices (16-bit or 32-bit) at `at` (`bytes` of
/// title memory, at least the indices), read as [`soft_reads`] says; `None`
/// if they cannot be read.
fn max_index(at: u64, bytes: u64, count: u32, sixteen: bool) -> Option<u32> {
    if soft_reads()
        && let Some(most) = max_index_read(at, bytes, count, sixteen)
    {
        soft_read_noted(true);
        return Some(most);
    }
    soft_read_noted(false);
    max_index_in_place(at, bytes, count, sixteen)
}

/// [`max_index`] from one copy ([`read_title`]), `None` if it cannot be made
/// (the caller then reads in place).
fn max_index_read(at: u64, bytes: u64, count: u32, sixteen: bool) -> Option<u32> {
    let b = read_title(at, bytes as usize)?;
    let n = count as usize;
    Some(if sixteen {
        b.get(..n.checked_mul(2)?)?
            .chunks_exact(2)
            .map(|c| u32::from(u16::from_le_bytes([c[0], c[1]])))
            .max()
            .unwrap_or(0)
    } else {
        b.get(..n.checked_mul(4)?)?.chunks_exact(4).map(|c| word_at(c, 0)).max().unwrap_or(0)
    })
}

/// [`max_index`] read in place, after [`title_readable`].
fn max_index_in_place(at: u64, bytes: u64, count: u32, sixteen: bool) -> Option<u32> {
    if !title_readable(at, bytes) {
        return None;
    }
    let n = count as usize;
    // SAFETY: `title_readable(at, bytes)` verified the `count` indices
    // (`bytes` is at least their size).
    Some(unsafe {
        if sixteen {
            std::slice::from_raw_parts(at as *const u16, n).iter().copied().max().map_or(0, u32::from)
        } else {
            std::slice::from_raw_parts(at as *const u32, n).iter().copied().max().unwrap_or(0)
        }
    })
}

/// A transform's 48 bytes at `at`, read as [`soft_reads`] says; `None` if
/// they cannot be read.
fn transform_bytes(at: u64) -> Option<[u8; 48]> {
    if soft_reads()
        && let Some(b) = transform_read(at)
    {
        soft_read_noted(true);
        return Some(b);
    }
    soft_read_noted(false);
    transform_in_place(at)
}

/// [`transform_bytes`] from one copy ([`read_title`]); `None` if it cannot be
/// made (the caller then reads in place).
fn transform_read(at: u64) -> Option<[u8; 48]> {
    read_title(at, 48)?.try_into().ok()
}

/// [`transform_bytes`] read in place, after [`title_readable`].
fn transform_in_place(at: u64) -> Option<[u8; 48]> {
    // SAFETY: `title_readable(at, 48)` verified.
    title_readable(at, 48).then(|| unsafe { (at as *const [u8; 48]).read_unaligned() })
}

#[inline]
fn align_stage(stage: &mut Vec<u8>) -> u64 {
    let rem = stage.len() & 15;
    if rem != 0 {
        stage.resize(stage.len() + (16 - rem), 0);
    }
    stage.len() as u64
}

/// Decodes the title's meshlet-compressed index buffer (`IndexFormat == 53`,
/// `DXGI_FORMAT_R16_TYPELESS`) into standard `DXGI_FORMAT_R16_UINT` indices
/// appended into `stage`. Also gives the title memory it read, from
/// `ib_va & !3` on (the header, meshlets and packed triangles, then the
/// vertex indices as far as the triangles reach), and with `need_stamp` its
/// stamp ([`stamp_of`]; 0 without).
///
/// Format (verified against `XboxBvhBuilder.dll::LoadTriangles`):
/// - `[0..4]`: `num_meshlets = w0 & 0x1FFFF`
/// - `[4..8]`: `num_packed_tris = w1`
/// - `[12 .. 12 + num_meshlets*16]`: 16-byte meshlet headers;
///   `base_vi = ((m0 << 2) & 0x10000) | (m1 & 0xFFFF)`
/// - `[packed_tris_off .. packed_tris_off + num_packed_tris*4]`: 4-byte packed
///   triangles `(i0_loc:7, i1_loc:7, i2_loc:7, meshlet_id:11)`
/// - `[vertex_indices_off ..]`: `u16` vertex indices referenced by `base_vi + i_loc`
///
/// The answer is `(where the triangles went in `stage`, how many indices,
/// the bytes of title memory read from `ib_va & !3` on, their stamp)`.
fn decode_title_meshlet_ib(
    ib_va: u64,
    icount: u32,
    vertex_count: u32,
    flip_winding: bool,
    need_stamp: bool,
    stage: &mut Vec<u8>,
) -> Option<(u64, u32, u64, u64)> {
    if soft_reads()
        && let Some(done) =
            decode_title_meshlet_ib_read(ib_va, icount, vertex_count, flip_winding, need_stamp, stage)
    {
        soft_read_noted(true);
        return done;
    }
    soft_read_noted(false);
    decode_title_meshlet_ib_in_place(ib_va, icount, vertex_count, flip_winding, need_stamp, stage)
}

/// [`decode_title_meshlet_ib_in_place`] from copies ([`read_title`]): `None`
/// if a part could not be read (the caller then reads in place), else the
/// decode's answer, the same triangles.
fn decode_title_meshlet_ib_read(
    ib_va: u64,
    icount: u32,
    vertex_count: u32,
    flip_winding: bool,
    need_stamp: bool,
    stage: &mut Vec<u8>,
) -> Option<Option<(u64, u32, u64, u64)>> {
    let ib = ib_va & !3;
    let req_tris = icount / 3;
    if ib == 0 || req_tris == 0 || vertex_count == 0 {
        return Some(None);
    }
    let head = read_title(ib, 12)?;
    let num_meshlets = word_at(&head, 0) & 0x1_FFFF;
    let num_packed_tris = word_at(&head, 4);
    let tris = req_tris.min(num_packed_tris);
    if num_meshlets == 0 || tris == 0 {
        return Some(None);
    }
    // The meshlet headers and the triangles decoded, no further: the read in
    // place also asked about every packed triangle, but needs none past
    // `tris`, and copies of garbage headers would be unbounded.
    let packed_tris_off = 12usize.checked_add((num_meshlets as usize).checked_mul(16)?)?;
    let used_end = packed_tris_off.checked_add((tris as usize).checked_mul(4)?)?;
    let vertex_indices_off = (packed_tris_off as u64).checked_add(u64::from(num_packed_tris).checked_mul(4)?)?;
    // A stamp ([`meshlet_stamp`]) is one contiguous span from the header to
    // the last vertex index read: with one asked for, the packed triangles
    // past `tris` are copied too (the read in place already requires the
    // whole body readable). A header that is not one asks for more than
    // [`MAX_TITLE_READ`]: then the decode still gives its triangles, without
    // a stamp (the caller forces a build rather than trusting the address).
    let stamping = need_stamp && vertex_indices_off <= MAX_TITLE_READ;
    let body_len = if stamping { usize::try_from(vertex_indices_off).ok()? } else { used_end };
    let body = read_title(ib, body_len)?;
    let base_of = |meshlet_id: u32| {
        let m_off = 12 + meshlet_id as usize * 16;
        let (m0, m1) = (word_at(&body, m_off), word_at(&body, m_off + 4));
        ((m0 << 2) & 0x1_0000) | (m1 & 0xFFFF)
    };
    // The vertex indices the triangles reach (each at most `base_vi` (17
    // bits) + a 7-bit local index): just those are read. The scan is the
    // key's too ([`meshlet_reach`]), so the two cannot disagree about which
    // vertex-index bytes the build reads.
    let reach = meshlet_reach(
        &body,
        MeshletSpans {
            used_end: used_end as u64,
            vertex_indices: vertex_indices_off,
            tris,
            meshlets: num_meshlets,
        },
    );
    let vi_addr = ib.checked_add(vertex_indices_off)?;
    let vi = if reach == 0 {
        // The read in place still asks whether the vertex indices begin in a
        // readable page (`readable_len`), and drops the mesh if not: ask the
        // same, so the two paths agree on when a mesh is dropped.
        read_title(vi_addr, 2)?;
        Vec::new()
    } else {
        read_title(vi_addr, reach as usize * 2)?
    };
    let vi_at = |i: u32| u16::from_le_bytes([vi[i as usize * 2], vi[i as usize * 2 + 1]]);
    let (stage_off, decoded) = meshlet_triangles(
        ib_va,
        tris,
        num_meshlets,
        vertex_count,
        flip_winding,
        u64::from(reach),
        stage,
        |t| word_at(&body, packed_tris_off + t * 4),
        base_of,
        vi_at,
    );
    let source = if stamping { vertex_indices_off + vi.len() as u64 } else { 0 };
    let stamp = if stamping { stamp_of([&body[..], &vi[..]]) } else { 0 };
    Some(Some((stage_off, decoded, source, stamp)))
}

/// [`decode_title_meshlet_ib`] read in place, after [`title_readable`].
fn decode_title_meshlet_ib_in_place(
    ib_va: u64,
    icount: u32,
    vertex_count: u32,
    flip_winding: bool,
    need_stamp: bool,
    stage: &mut Vec<u8>,
) -> Option<(u64, u32, u64, u64)> {
    let ib = ib_va & !3;
    let req_tris = icount / 3;
    if ib == 0 || req_tris == 0 || vertex_count == 0 || !title_readable(ib, 12) {
        return None;
    }
    // SAFETY: `title_readable(ib, 12)` verified.
    let (w0, w1) = unsafe {
        let p = ib as *const u32;
        (p.read_unaligned(), p.add(1).read_unaligned())
    };
    let num_meshlets = w0 & 0x1_FFFF;
    let num_packed_tris = w1;
    let tris = req_tris.min(num_packed_tris);
    if num_meshlets == 0 || tris == 0 {
        return None;
    }
    let packed_tris_off = 12u64.checked_add(u64::from(num_meshlets) * 16)?;
    let vertex_indices_off = packed_tris_off.checked_add(u64::from(num_packed_tris) * 4)?;
    if !title_readable(ib, vertex_indices_off) {
        return None;
    }
    let vi_addr = ib.checked_add(vertex_indices_off)?;
    // A triangle reaches at most `base_vi` (17 bits) + a 7-bit local index:
    // no further than that is asked about (and made a mapping of the host's).
    let max_vi_u16s = readable_len(vi_addr, (0x1_FFFF + 0x7F + 1) * 2) / 2;
    if max_vi_u16s == 0 {
        return None;
    }

    let base_ptr = ib as *const u8;
    let packed_ptr = (ib + packed_tris_off) as *const u32;
    let vi_ptr = vi_addr as *const u16;
    let base_of = |meshlet_id: u32| {
        let m_off = 12usize + (meshlet_id as usize) * 16;
        // SAFETY: `meshlet_id < num_meshlets` is inside `[12, packed_tris_off)`.
        unsafe {
            let mp = base_ptr.add(m_off).cast::<u32>();
            let (m0, m1) = (mp.read_unaligned(), mp.add(1).read_unaligned());
            ((m0 << 2) & 0x1_0000) | (m1 & 0xFFFF)
        }
    };
    // The vertex indices the triangles reach, for the stamp: the same scan
    // [`meshlet_reach`] makes for the read from copies and the rehydrate key,
    // repeated here over the title's mapping rather than a copy of it (a copy
    // would undo what this path avoids).
    let mut reach = 0u32;
    for t in 0..tris as usize {
        // SAFETY: `title_readable(ib, vertex_indices_off)` covers every packed triangle.
        let packed = unsafe { packed_ptr.add(t).read_unaligned() };
        let meshlet_id = (packed >> 21) & 0x7FF;
        if meshlet_id < num_meshlets {
            let max_loc = (packed & 0x7F).max((packed >> 7) & 0x7F).max((packed >> 14) & 0x7F);
            reach = reach.max(base_of(meshlet_id) + max_loc + 1);
        }
    }
    let (stage_off, decoded) = meshlet_triangles(
        ib_va,
        tris,
        num_meshlets,
        vertex_count,
        flip_winding,
        max_vi_u16s,
        stage,
        // SAFETY: `title_readable(ib, vertex_indices_off)` covers all packed tris.
        |t| unsafe { packed_ptr.add(t).read_unaligned() },
        base_of,
        // SAFETY: `base_vi + max_loc < max_vi_u16s` is checked by the loop
        // before each read (`readable_len` counted those u16s).
        |i| unsafe { vi_ptr.add(i as usize).read_unaligned() },
    );
    // The stamp of what was read: the body up to the vertex indices, then as
    // many indices as the triangles reach and the pages hold (the copy can
    // fail if the mapping changed between the count and the copy: then no
    // stamp, and the caller forces a build rather than trusting the address).
    // A body past [`MAX_TITLE_READ`] is not stamped.
    let stamping = need_stamp && vertex_indices_off <= MAX_TITLE_READ;
    let (source, stamp) = if stamping {
        let vi_len = u64::from(reach.min(max_vi_u16s as u32)) * 2;
        let body = usize::try_from(vertex_indices_off).ok().and_then(|len| read_title(ib, len));
        let vi = if vi_len == 0 {
            Some(Vec::new())
        } else {
            usize::try_from(vi_len).ok().and_then(|len| read_title(vi_addr, len))
        };
        match (body, vi) {
            (Some(body), Some(vi)) => (vertex_indices_off + vi_len, stamp_of([&body[..], &vi[..]])),
            _ => (0, 0),
        }
    } else {
        (0, 0)
    };
    Some((stage_off, decoded, source, stamp))
}

/// One meshlet index buffer's triangles, from whatever holds its bytes:
/// `packed_at(t)` the `t`th packed triangle, `base_of(meshlet_id)` the
/// meshlet's first vertex index and `vi_at(i)` the `i`th 16-bit index. The
/// copies and the reads in place share the rule, so the triangles are the
/// same bytes whichever read them.
#[allow(clippy::too_many_arguments)]
fn meshlet_triangles(
    ib_va: u64,
    tris: u32,
    num_meshlets: u32,
    vertex_count: u32,
    flip_winding: bool,
    max_vi_u16s: u64,
    stage: &mut Vec<u8>,
    packed_at: impl Fn(usize) -> u32,
    base_of: impl Fn(u32) -> u32,
    vi_at: impl Fn(u32) -> u16,
) -> (u64, u32) {
    let stage_off = align_stage(stage);
    stage.reserve((tris as usize) * 6);
    let mut bad_tris = 0u32;

    for t in 0..tris as usize {
        let packed = packed_at(t);
        let i0_loc = packed & 0x7F;
        let i1_loc = (packed >> 7) & 0x7F;
        let i2_loc = (packed >> 14) & 0x7F;
        let meshlet_id = (packed >> 21) & 0x7FF;
        if meshlet_id >= num_meshlets {
            bad_tris += 1;
            stage.extend_from_slice(&[0u8; 6]);
            continue;
        }
        let base_vi = base_of(meshlet_id);
        let max_loc = i0_loc.max(i1_loc).max(i2_loc);
        if u64::from(base_vi + max_loc) >= max_vi_u16s {
            bad_tris += 1;
            stage.extend_from_slice(&[0u8; 6]);
            continue;
        }
        let (mut v0, v1, mut v2) = (vi_at(base_vi + i0_loc), vi_at(base_vi + i1_loc), vi_at(base_vi + i2_loc));
        if flip_winding {
            std::mem::swap(&mut v0, &mut v2);
        }
        let tri = [u32::from(v0), u32::from(v1), u32::from(v2)];
        if sane_triangle(tri, vertex_count) != tri {
            bad_tris += 1;
            stage.extend_from_slice(&[0u8; 6]);
            continue;
        }
        stage.extend_from_slice(&v0.to_le_bytes());
        stage.extend_from_slice(&v1.to_le_bytes());
        stage.extend_from_slice(&v2.to_le_bytes());
    }
    if bad_tris > 0 {
        static BAD_MESHLET: AtomicU64 = AtomicU64::new(0);
        if BAD_MESHLET.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                ib = format_args!("{ib_va:#x}"),
                tris,
                bad_tris,
                num_meshlets,
                vertex_count,
                "hwrt: meshlet IB had out-of-range triangles (degenerated)"
            );
        }
    }
    (stage_off, tris * 3)
}

/// Decodes the title's 24-24-16 quantized 3D vertex buffer (`VertexFormat == 16`,
/// `DXGI_FORMAT_R32G32_FLOAT`, 8 bytes/vertex) into standard
/// `DXGI_FORMAT_R32G32B32_FLOAT` (`stride = 12`) appended into `stage`.
///
/// Quantization header lives at `vb_va - 0x20` (`XboxBvhBuilder.dll` binds
/// `vb_va - 0x80` and reads `+0x60` and `+0x70`):
/// - `vb - 0x20`: `bias: [f32; 3]`, `swizzle: u32` (`0`, `1`, `2`)
/// - `vb - 0x10`: `scale: [f32; 3]`
fn decode_title_quant24_vb(
    vb_va: u64,
    vcount: u32,
    stride: u64,
    stage: &mut Vec<u8>,
) -> Option<(u64, [f32; 3], [f32; 3], u32, [f32; 3], Extrema)> {
    if soft_reads()
        && let Some(done) = decode_title_quant24_vb_read(vb_va, vcount, stride, stage)
    {
        soft_read_noted(true);
        return done;
    }
    soft_read_noted(false);
    decode_title_quant24_vb_in_place(vb_va, vcount, stride, stage)
}

/// [`decode_title_quant24_vb_in_place`] from one copy of the header and the
/// vertices ([`read_title`]): `None` if it could not be read (the caller then
/// reads in place), else the decode's answer, the same positions and extrema.
#[allow(clippy::type_complexity)]
fn decode_title_quant24_vb_read(
    vb_va: u64,
    vcount: u32,
    stride: u64,
    stage: &mut Vec<u8>,
) -> Option<Option<(u64, [f32; 3], [f32; 3], u32, [f32; 3], Extrema)>> {
    let actual_stride = (stride & 0x7FFF).max(8) as usize;
    if vb_va < 0x20 || vcount == 0 {
        return Some(None);
    }
    let vbytes = (vcount as usize - 1).checked_mul(actual_stride)?.checked_add(8)?;
    let b = read_title(vb_va - 0x20, 0x20usize.checked_add(vbytes)?)?;
    let f = |i: usize| f32::from_bits(word_at(&b, i * 4));
    let (bias, swizzle, scale) = ([f(0), f(1), f(2)], word_at(&b, 12), [f(4), f(5), f(6)]);
    if !bias.iter().all(|f| f.is_finite()) || !scale.iter().all(|f| f.is_finite()) {
        return Some(None);
    }
    let (stage_off, first_pos, extrema) = quant24_positions(
        vcount,
        bias,
        scale,
        swizzle,
        stage,
        |i| {
            let at = 0x20 + i * actual_stride;
            (word_at(&b, at), word_at(&b, at + 4))
        },
    );
    Some(Some((stage_off, bias, scale, swizzle, first_pos, extrema)))
}

/// [`decode_title_quant24_vb`] read in place, after [`title_readable`].
#[allow(clippy::type_complexity)]
fn decode_title_quant24_vb_in_place(
    vb_va: u64,
    vcount: u32,
    stride: u64,
    stage: &mut Vec<u8>,
) -> Option<(u64, [f32; 3], [f32; 3], u32, [f32; 3], Extrema)> {
    let actual_stride = (stride & 0x7FFF).max(8);
    if vb_va < 0x20 || vcount == 0 || !title_readable(vb_va - 0x20, 0x20) {
        return None;
    }
    let vbytes = u64::from(vcount.saturating_sub(1))
        .checked_mul(actual_stride)?
        .checked_add(8)?;
    if !title_readable(vb_va, vbytes) {
        return None;
    }
    // SAFETY: `title_readable(vb_va - 0x20, 0x20)` verified.
    let (bias, swizzle, scale) = unsafe {
        let h = (vb_va - 0x20) as *const u32;
        (
            [
                f32::from_bits(h.read_unaligned()),
                f32::from_bits(h.add(1).read_unaligned()),
                f32::from_bits(h.add(2).read_unaligned()),
            ],
            h.add(3).read_unaligned(),
            [
                f32::from_bits(h.add(4).read_unaligned()),
                f32::from_bits(h.add(5).read_unaligned()),
                f32::from_bits(h.add(6).read_unaligned()),
            ],
        )
    };
    if !bias.iter().all(|f| f.is_finite()) || !scale.iter().all(|f| f.is_finite()) {
        return None;
    }
    let (stage_off, first_pos, extrema) = quant24_positions(
        vcount,
        bias,
        scale,
        swizzle,
        stage,
        // SAFETY: `title_readable(vb_va, vbytes)` verified.
        |i| unsafe {
            let p = (vb_va + (i as u64) * actual_stride) as *const u32;
            (p.read_unaligned(), p.add(1).read_unaligned())
        },
    );
    Some((stage_off, bias, scale, swizzle, first_pos, extrema))
}

/// The extrema of one decoded geometry's positions, taken as
/// [`quant24_positions`] decodes each vertex: the largest magnitude of any
/// component, and the box the vertices span (per-axis bounds; the AABB extent
/// is their difference). Non-finite positions are left out — [`sane_position`]
/// makes an insane vertex NaN so the build retires its triangles, and a NaN
/// bound would say nothing about the geometry — so a buffer whose every
/// vertex was insane reports no extent, as it was given no geometry.
///
/// `report_line` reads it (`LVINUX_HW_RT_EDGE`, on unless `0`) for the giant
/// triangle slivers seen in play with hardware RT: a decoded geometry whose
/// positions span a world-sized box is the one to look at, and its console
/// vertex buffer VA says which geometry it was.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Extrema {
    max_abs: f32,
    min: [f32; 3],
    max: [f32; 3],
}

impl Extrema {
    fn new() -> Self {
        Extrema { max_abs: 0.0, min: [f32::INFINITY; 3], max: [f32::NEG_INFINITY; 3] }
    }

    /// One decoded vertex: shifts the box and the largest component seen.
    fn add(&mut self, p: [f32; 3]) {
        if !p.iter().all(|c| c.is_finite()) {
            return;
        }
        for (axis, &c) in p.iter().enumerate() {
            self.max_abs = self.max_abs.max(c.abs());
            self.min[axis] = self.min[axis].min(c);
            self.max[axis] = self.max[axis].max(c);
        }
    }

    /// The AABB's length per axis: zero on an axis no vertex touched.
    fn extent(&self) -> [f32; 3] {
        std::array::from_fn(|axis| {
            let (min, max) = (self.min[axis], self.max[axis]);
            if min <= max { max - min } else { 0.0 }
        })
    }
}

/// The positions of `vcount` 24-24-16 vertices appended into `stage`,
/// `words_at(i)` giving vertex `i`'s two words: the copies and the reads in
/// place decode them by the same rule, and append the same bytes. The extrema
/// of the positions appended ([`Extrema`]) come back with them, for the
/// periodic report: the CPU already touches every vertex, so they cost two
/// compares a vertex.
fn quant24_positions(
    vcount: u32,
    bias: [f32; 3],
    scale: [f32; 3],
    swizzle: u32,
    stage: &mut Vec<u8>,
    words_at: impl Fn(usize) -> (u32, u32),
) -> (u64, [f32; 3], Extrema) {
    let stage_off = align_stage(stage);
    stage.reserve((vcount as usize) * 12);
    let mut first_pos = [0.0f32; 3];
    let mut extrema = Extrema::new();
    for i in 0..vcount as usize {
        let (w0, w1) = words_at(i);
        let q0 = w0 >> 8;
        let q1 = ((w1 & 0xFFFF) << 8) | (w0 & 0xFF);
        let q2 = w1 >> 16;
        let a = scale[0].mul_add(q0 as f32, bias[0]);
        let b = scale[1].mul_add(q1 as f32, bias[1]);
        let c = scale[2].mul_add(q2 as f32, bias[2]);
        let pos = sane_position(match swizzle {
            0 => [c, b, a],
            1 => [b, c, a],
            _ => [a, b, c],
        });
        extrema.add(pos);
        if i == 0 {
            first_pos = pos;
        }
        stage.extend_from_slice(&pos[0].to_le_bytes());
        stage.extend_from_slice(&pos[1].to_le_bytes());
        stage.extend_from_slice(&pos[2].to_le_bytes());
    }
    (stage_off, first_pos, extrema)
}

// ---------------------------------------------------------------------------
// What the builds are given: indices in range, sane positions, a place for
// every geometry (#3706)
// ---------------------------------------------------------------------------

/// The bits of 1e10 as an `f32`: a position component whose magnitude's bits
/// are above these is farther than 1e10, infinite or NaN (`copy_vb` compares
/// the same bits).
const FAR_BITS: u32 = 0x5015_02F9;
/// A quiet NaN: a vertex DXR is given with it makes its triangle inactive.
const NAN_BITS: u32 = 0x7FC0_0000;

/// A vertex position as the builds are given it: with a component not finite
/// or farther than 1e10, NaN (an inactive triangle, which a build must take;
/// infinities and huge values it need not). The rule of `copy_vb`, for the
/// vertices decoded on the CPU. (Idea from mrvdkpro/LVInux-NativeRT.)
fn sane_position(p: [f32; 3]) -> [f32; 3] {
    if p.iter().any(|c| c.to_bits() & 0x7FFF_FFFF > FAR_BITS) {
        [f32::from_bits(NAN_BITS); 3]
    } else {
        p
    }
}

/// A triangle's indices as the builds are given them: one naming a vertex at
/// or past `vertex_count` becomes `0,0,0` (degenerate: it keeps its place, so
/// `PrimitiveIndex` stays the title's). The rule of `clamp_ib`, for the
/// indices decoded on the CPU. (Idea from mrvdkpro/LVInux-NativeRT.)
fn sane_triangle(t: [u32; 3], vertex_count: u32) -> [u32; 3] {
    if t.iter().any(|&i| i >= vertex_count) { [0; 3] } else { t }
}

/// The copies made on the card before a BLAS build: `clamp_ib` (title
/// indices, 16 or 32 bits, to 32-bit ones in range) and `copy_vb` (float
/// positions to float3 with [`sane_position`]'s rule). Integer work on the
/// bits only, so no compiler folds a NaN test away. Sources are read through
/// a root view 16-byte aligned, `src_bias` bytes in.
///
/// A triangle's or a vertex's bytes are read with one `Load2`/`Load3` rather
/// than one scalar `Load` per component (ReTerry `7645e47`, v0.9.0 `hwrt.rs`
/// `:1137`/`:1159`): three indices are 12 bytes in one `Load3` (32-bit
/// indices) or 6 bytes in one `Load2` (16-bit, from the 4-byte word that
/// holds them), and a float3/float2 position is 12/8 bytes in one
/// `Load3`/`Load2`.
const SANITIZE_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), UAV(u0)"

cbuffer Params : register(b0) {
    uint count;     // triangles (clamp_ib) or vertices (copy_vb)
    uint limit;     // vertex count (clamp_ib) or source stride in bytes (copy_vb)
    uint src_bias;
    uint mode;      // clamp_ib: 1 for 32-bit indices; copy_vb: components (2 or 3)
};
ByteAddressBuffer g_src : register(t0);
RWByteAddressBuffer g_dst : register(u0);

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void clamp_ib(uint3 tid : SV_DispatchThreadID) {
    uint t = tid.x;
    if (t >= count) {
        return;
    }
    uint3 tri;
    if (mode == 1) {
        tri = g_src.Load3(src_bias + t * 12);
    } else {
        uint at = src_bias + t * 6;
        uint2 w = g_src.Load2(at & ~3u);
        tri = (at & 2u) != 0
            ? uint3(w.x >> 16, w.y & 0xFFFFu, w.y >> 16)
            : uint3(w.x & 0xFFFFu, w.x >> 16, w.y & 0xFFFFu);
    }
    if (tri.x >= limit || tri.y >= limit || tri.z >= limit) {
        tri = uint3(0, 0, 0);
    }
    g_dst.Store3(t * 12, tri);
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void copy_vb(uint3 tid : SV_DispatchThreadID) {
    uint v = tid.x;
    if (v >= count) {
        return;
    }
    uint at = src_bias + v * limit;
    uint3 p = mode >= 3 ? g_src.Load3(at) : uint3(g_src.Load2(at), 0u);
    uint3 m = p & 0x7FFFFFFFu;
    if (m.x > 0x501502F9u || m.y > 0x501502F9u || m.z > 0x501502F9u) {
        p = uint3(0x7FC00000u, 0x7FC00000u, 0x7FC00000u);
    }
    g_dst.Store3(v * 12, p);
}
"#;

/// The most threads one of the sanitising copies is given (one dimension of
/// 64-thread groups).
const SANITIZE_MOST: u32 = 65_535 * 64;

/// The smallest piece of scratch or instance memory handed out.
const LEASE_MIN: u64 = 64 << 10;
/// The most bytes of pieces given back kept for the next builds; past it a
/// piece given back is let go.
const LEASE_SPARE: u64 = 256 << 20;
/// The cap while the card is over its budget (target/mapping-churn-plan.md
/// §4.2(a)): enough for the pieces a build in flight may still hold, not for
/// the spares — the run had 230 MB of lease spares against the 256 MiB cap
/// while 9,820 MB was in use of a 7,970 MB budget. Only spares the pool
/// holds change hands: the take path and every piece a list holds are
/// untouched.
const LEASE_TRIM: u64 = 32 << 20;
/// How long a spare piece nobody takes is kept: `LVINUX_AS_IDLE_SECS`
/// seconds, ten by default, `0` for never. Fork
/// `crates/victory-gpu/src/hwrt.rs:1273` (`LEASE_IDLE_MS`), whose
/// `docs/HWRT.md:30` says "spare build memory nobody takes for 10 s is also
/// let go".
const LEASE_IDLE_MS: u64 = 10_000;

/// [`LEASE_IDLE_MS`] as the environment says it, read once.
fn lease_idle_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| match std::env::var_os("LVINUX_AS_IDLE_SECS") {
        None => LEASE_IDLE_MS,
        Some(value) => value
            .to_str()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .map_or(LEASE_IDLE_MS, |secs| secs.saturating_mul(1000)),
    })
}

/// Milliseconds since the first spare was given back: the monotonic clock
/// the spare aging weighs, one `Instant` for the process so stamps from
/// different pools are comparable.
fn lease_now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let elapsed = START.get_or_init(std::time::Instant::now).elapsed().as_millis();
    u64::try_from(elapsed).unwrap_or(u64::MAX)
}

/// The cap on the pieces a reset list gives back ([`LeasePool::give`]):
/// [`LEASE_SPARE`] while the card is within its budget, [`LEASE_TRIM`] once
/// it is over (`used > budget`; the budget already has the headroom taken
/// off, as [`crate::host::Host::video_memory`] returns it). `None` (no host
/// made, or the query failed, as on a removed device): the full cap — the
/// old behaviour, and no state to shrink spares on a guess.
fn lease_cap(video_memory: Option<[u64; 4]>) -> u64 {
    match video_memory {
        Some([budget, used, ..]) if used > budget => LEASE_TRIM,
        _ => LEASE_SPARE,
    }
}

/// The card's memory as the lease trim weighs it, read from the host if it
/// has been made (never makes it): one DXGI query per piece given back, on
/// the thread resetting the list, before the lease lock is taken.
fn lease_video_memory() -> Option<[u64; 4]> {
    crate::host::host_made().and_then(|host| host.video_memory())
}

/// Pieces of card memory for the structure builds' scratch, instances and
/// sanitised copies, by size (powers of two from [`LEASE_MIN`]). A piece
/// taken is the taker's alone until it is given back, which happens when the
/// list that used it is reset after its last execution ([`HostList::hold`]):
/// two lists, or two executions in flight, never share one. Before, one
/// scratch buffer and one instance buffer served every list. (Idea from
/// akimfomin/VIctory-NVIDIA-Lab issue #8 (TuxBox #455).)
struct LeasePool<T> {
    /// Size, piece, when it was given back (ms, [`lease_now_ms`]).
    free: Vec<(u64, T, u64)>,
    free_bytes: u64,
    /// Pieces given back while the trimmed cap was in force ([`LEASE_TRIM`]),
    /// and what it let go then — spares it evicted and pieces it turned
    /// away — the extra churn the trim made, for the report line. The full
    /// cap's refusals are the old path and are not counted.
    trimmed: u64,
    trimmed_away: u64,
    /// Spare pieces let go for lying idle ([`LeasePool::trim_aged`]), and
    /// their bytes (info only).
    aged: u64,
    aged_away: u64,
}

impl<T> LeasePool<T> {
    const fn new() -> Self {
        Self { free: Vec::new(), free_bytes: 0, trimmed: 0, trimmed_away: 0, aged: 0, aged_away: 0 }
    }

    /// The size of the piece that holds `bytes`.
    fn bucket(bytes: u64) -> u64 {
        bytes.max(LEASE_MIN).next_power_of_two()
    }

    /// A free piece of size `bucket`, if one was given back.
    fn take(&mut self, bucket: u64) -> Option<T> {
        let i = self.free.iter().rposition(|(b, ..)| *b == bucket)?;
        let (b, piece, _) = self.free.swap_remove(i);
        self.free_bytes -= b;
        Some(piece)
    }

    /// The free pieces by bucket, smallest first: `(size, count)` for every
    /// size that has one. From `free` itself, so the histogram cannot say
    /// something the pool does not hold.
    fn buckets(&self) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        for &(bucket, ..) in &self.free {
            let mut found = false;
            for entry in &mut out {
                if entry.0 == bucket {
                    entry.1 += 1;
                    found = true;
                    break;
                }
            }
            if !found {
                out.push((bucket, 1));
            }
        }
        out.sort_unstable_by_key(|&(size, _)| size);
        out
    }

    /// `piece` (of size `bucket`) given back at `now`, and whatever the pool
    /// lets go for the caller to free: the spares that have lain `idle`
    /// milliseconds ([`LEASE_IDLE_MS`]; 0 is off) via [`Self::trim_aged`],
    /// then the old cap rules. Within the budget (`cap` is the full
    /// [`LEASE_SPARE`]) a piece is kept unless the spares are at their most
    /// — the old path, byte for byte. Over the budget the cap is
    /// [`LEASE_TRIM`] and it holds at once: the oldest spares go first (the
    /// least likely to be asked for next), so the pool is at or under the
    /// cap after this, not only once its pieces are next taken. Nothing a
    /// list holds is touched: only what a reset list already gave back.
    fn give(&mut self, bucket: u64, piece: T, cap: u64, now: u64, idle: u64) -> Vec<T> {
        let mut let_go = self.trim_aged(now, idle);
        let trimmed = cap < LEASE_SPARE;
        if trimmed {
            self.trimmed += 1;
            while self.free_bytes + bucket > cap {
                let Some(entry) = self.free.first() else { break };
                let size = entry.0;
                let (_, spare, _) = self.free.remove(0);
                self.free_bytes -= size;
                self.trimmed_away += 1;
                let_go.push(spare);
            }
        }
        if self.free_bytes + bucket > cap {
            if trimmed {
                self.trimmed_away += 1;
            }
            let_go.push(piece);
            return let_go;
        }
        self.free_bytes += bucket;
        self.free.push((bucket, piece, now));
        let_go
    }

    /// Takes out the spares that have lain `idle` milliseconds at `now`
    /// (none while `idle` is 0). Fork
    /// `crates/victory-gpu/src/hwrt.rs:1348-1379`: a piece nobody has taken
    /// for ten seconds is not going to be, and it holds the spare bound while
    /// smaller pieces are made anew.
    fn trim_aged(&mut self, now: u64, idle: u64) -> Vec<T> {
        if idle == 0 {
            return Vec::new();
        }
        let mut gone = Vec::new();
        let mut i = 0;
        while i < self.free.len() {
            if now.saturating_sub(self.free[i].2) >= idle {
                let (bucket, piece, _) = self.free.swap_remove(i);
                self.free_bytes -= bucket;
                self.aged += 1;
                self.aged_away += bucket;
                gone.push(piece);
            } else {
                i += 1;
            }
        }
        gone
    }
}

/// A bucket size as the report line says it: buckets are powers of two from
/// 64 KiB, so a whole number of megabytes or of kilobytes.
fn bucket_text(bytes: u64) -> String {
    if bytes >= (1 << 20) && bytes.is_multiple_of(1 << 20) {
        format!("{}M", bytes >> 20)
    } else {
        format!("{}K", bytes >> 10)
    }
}

/// The lease pool's part of the `hardware RT inputs` line after `spare MB`:
/// the trim's counters ([`LeasePool::give`]) and the spares by bucket
/// ([`LeasePool::buckets`]). Reads the pool only: the caller holds its lock.
fn spare_text<T>(pool: &LeasePool<T>) -> String {
    let mut text = format!(
        ", trimmed {} ({} let go), aged {} ({} let go), spare buckets",
        pool.trimmed, pool.trimmed_away, pool.aged, pool.aged_away
    );
    let buckets = pool.buckets();
    if buckets.is_empty() {
        text.push_str(" none");
    }
    for (size, count) in buckets {
        text.push_str(&format!(" {}x{}", bucket_text(size), count));
    }
    text
}

/// A piece of [`LeasePool`] that a list holds until it is reset.
struct Lease {
    buffer: Option<ID3D12Resource>,
    bucket: u64,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Lease {}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(buffer) = self.buffer.take() else { return };
        let let_go = match manager() {
            Some(mgr) => {
                // The card is read here, before the lease lock: `video_memory`
                // is a DXGI query that takes no lock of the pool (and the
                // pool's own lock is held only for `give`), so a slow query
                // can never serialise the give path or deadlock with it.
                let cap = lease_cap(lease_video_memory());
                let (now, idle) = (lease_now_ms(), lease_idle_ms());
                mgr.leases
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .give(self.bucket, buffer, cap, now, idle)
            }
            None => vec![buffer],
        };
        for buffer in let_go {
            retire_resource(buffer);
        }
    }
}

/// The BLAS buffers a TLAS may name (those of the remap table it was built
/// from): kept with it until it is built again or let go, then retired, so
/// that a BLAS built anew elsewhere or evicted is never freed under a TLAS
/// still used. (Idea from akimfomin/VIctory-NVIDIA-Lab issue #8 (TuxBox
/// #455).)
#[derive(Default)]
struct BlasRefs {
    #[allow(dead_code)]
    held: Vec<ID3D12Resource>,
    /// Their memory ([`BlasMemory`]): counted pinned while a TLAS or a
    /// table in flight holds it.
    #[allow(dead_code)]
    memory: Vec<Arc<BlasMemory>>,
    /// The table's slot count: [`Feedback`] reads at most this many words.
    cap: usize,
    /// The populated `(slot, console BLAS)` pairs in ascending slot order, so
    /// [`Feedback`] scans the slots the table names instead of every empty
    /// one (ReTerry v0.9.0 `6161d06`, `hwrt.rs:1663`). Empty on a table built
    /// without feedback: no mark was written for it.
    active_slots: Vec<(u32, u64)>,
    /// The console BLASes the table names, for a top level the content skip
    /// leaves in place: it uploads no table and reads back no marks, so it
    /// names these again at every frame it stays ([`name_kept_top_level`]).
    /// Both shapes of the table fill it — the sampled one with the slots
    /// [`Feedback`] scans, a frame without a sample from the entries the
    /// table inserted — so a build that samples nothing still has the live
    /// keys its kept structure resolves through.
    keys: Vec<u64>,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for BlasRefs {}
// SAFETY: as above.
unsafe impl Sync for BlasRefs {}

/// The BLASes a top level the content skip leaves in place names again at
/// `frame` (`LVINUX_HW_RT_CONTENT_SKIP`), as a completed feedback pass does
/// ([`BlasLru::complete`]): the keys of the table it was last built from are
/// what its instances resolve through. A build without a sample uploads no
/// table and reads back no marks, so without this its instances would age out
/// of the LRU ([`BlasLru::victims`]) while every frame still traces them.
fn name_kept_top_level(lru: &mut BlasLru, frame: u64, refs: &BlasRefs) {
    lru.named(frame, refs.keys.iter().copied());
}

// ---------------------------------------------------------------------------
// BLAS memory budget, least recently used out (#3706)
// ---------------------------------------------------------------------------

// #3706: BLASes went only when the title freed their memory. RTX 4090: AS
// memory 370 MB at 3 min, 1,583 MB at 20 min (10.2k BLAS live); RTX 5070 Ti
// 16 GB: the card's memory grew 1.1-1.2 GB per 3 min, past the budget within
// 4 min, then a device loss. Past a budget, the BLASes no TLAS instance named
// for longest go; one named again is built again from the title's last
// request (through the per-frame budget, its instances masked meanwhile).
// Which BLASes the instances name is known only on the card: the remap marks
// the table slots it finds ([`REMAP_HLSL`], `g_used`), copied back and read
// once the list is reset after its last execution ([`Feedback`]). (Point of
// akimfomin on #3706: never free under a TLAS still in flight.)

/// The BLAS budget: this share (percent) of the card's local budget (DXGI)...
const BLAS_BUDGET_SHARE: u64 = 10;
/// ...at most...
const BLAS_BUDGET_MOST: u64 = 1536 << 20;
/// ...and at least (before the budget is known too).
const BLAS_BUDGET_LEAST: u64 = 256 << 20;
/// Past the budget, BLASes go until live is this share (percent) of it.
const BLAS_EVICT_DOWN_TO: u64 = 90;
/// A BLAS named by an instance (or asked for by the title) in the last this
/// many frames whose TLASes all came back stays.
const BLAS_KEEP_FRAMES: u64 = 120;
/// `LVINUX_AS_DEMOTE` (on unless `0`): an updatable bottom level the title
/// has stopped using is built again in full without `ALLOW_UPDATE`, so the
/// buffer's update reservation is not held. Fork
/// `crates/victory-gpu/src/hwrt.rs:1617-1637` (`VICTORY_HW_RT_DEMOTE`),
/// measured 1,695 MB -> 455 MB on an RX 9070 XT (`docs/HWRT.md:30`).
fn demote_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::toggled!("LVINUX_AS_DEMOTE"))
}

/// How many frames an updatable structure goes without a request or a TLAS
/// naming it before it is demoted: 300 (five seconds at 60 fps, ten at 30,
/// the fork's `DEMOTE_MS` at the frame rates this title runs).
/// `LVINUX_AS_DEMOTE_FRAMES` overrides it.
const DEMOTE_FRAMES: u64 = 300;

/// [`DEMOTE_FRAMES`] as the environment says it, read once.
fn demote_frames() -> u64 {
    static FRAMES: OnceLock<u64> = OnceLock::new();
    *FRAMES.get_or_init(|| {
        std::env::var_os("LVINUX_AS_DEMOTE_FRAMES")
            .and_then(|value| value.to_str().and_then(|text| text.trim().parse::<u64>().ok()))
            .unwrap_or(DEMOTE_FRAMES)
    })
}

/// The bytes of demote rebuilds admitted at one frame roll (16 MiB, one
/// always): they run on the card with the frame's lists, as the fork's
/// `DEMOTE_BYTES` do.
const DEMOTE_BYTES: u64 = 16 << 20;

/// Whether `flags` are of an updatable structure's build or refit and its
/// last use was `frames` frames ago.
fn demote_due(flags: u32, last: u64, frame: u64, frames: u64) -> bool {
    flags & (ALLOW_UPDATE_BIT | PERFORM_UPDATE_BIT) != 0 && frame.saturating_sub(last) >= frames
}

/// The keys to demote at one frame roll: `idle`, each one's key, input bytes
/// and last use; the ones used longest ago whose bytes come to `budget` at
/// most, one at least. Fork `demote_pick`
/// (`crates/victory-gpu/src/hwrt.rs:1747-1758`).
fn demote_pick(mut idle: Vec<(u64, u64, u64)>, budget: u64) -> Vec<u64> {
    idle.sort_unstable_by_key(|&(key, _, last)| (last, key));
    let mut sum = 0u64;
    idle.into_iter()
        .take_while(|&(_, bytes, _)| {
            let take = sum == 0 || sum.saturating_add(bytes) <= budget;
            sum = sum.saturating_add(bytes);
            take
        })
        .map(|(key, ..)| key)
        .collect()
}

/// The full build a demote issues for `recipe`: the request as recorded,
/// without `ALLOW_UPDATE` and without an update's `PERFORM_UPDATE`, at its
/// own destination. DXR lets a structure be updated only while it was built
/// with `ALLOW_UPDATE`, so the title's next refit request finds a source it
/// cannot update and is built in full instead (`hwrt.rs:7314-7389`).
fn demoted_recipe(recipe: &OwnedBuild) -> OwnedBuild {
    let mut recipe = recipe.clone();
    recipe.flags &= !(ALLOW_UPDATE_BIT | PERFORM_UPDATE_BIT);
    recipe.source_va = 0;
    recipe.is_rehydrate = false;
    recipe.postbuild.clear();
    recipe
}

/// A demote selected at a frame's roll, carried to its execution
/// ([`BlasQueue::demotes`]): the address's last request or naming when it was
/// selected, and the reuse key its last submitted build recorded. The
/// selection's proof is a frame old by the time the rebuild is given, so the
/// execution proves both still describe the address
/// ([`demote_unchanged`], [`HwRtManager::demote_still_exact`]).
struct DemoteCheck {
    last: u64,
    key: BlasKey,
}

/// Whether two reuse keys describe the same build: the same request over the
/// same input ranges, read at the same revisions.
fn same_key(a: &BlasKey, b: &BlasKey) -> bool {
    a.ranges == b.ranges && a.stamps == b.stamps && same_request(&a.request, &b.request)
}

/// Whether a demote selected at `last` still describes the address: `current`
/// is the key its structure was last built from now, and its last request or
/// naming. A newer `last` means the title asked for the address — or a TLAS
/// named it — since the selection, and a different key means a build or copy
/// has replaced the structure there: either way a rebuild of the selected
/// request would overwrite a structure the title asked for after it.
fn demote_unchanged(selected: &BlasKey, last: u64, current: Option<(&BlasKey, u64)>) -> bool {
    current.is_some_and(|(key, now)| now == last && same_key(key, selected))
}

/// The demote, since the start: 0 rebuilds given, 1 their input bytes, 2
/// idle structures not demoted because the address no longer holds a built
/// updatable BLAS, 3 because an input copy moved since its key was taken, 4
/// abandoned at execution because the address was asked for, copied or built
/// again since its selection ([`HwRtManager::execute_demotes`]).
static DEMOTE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// BLASes evicted per frame, at most.
const BLAS_EVICT_PER_FRAME: usize = 512;
/// A TLAS whose marks have not come back after this many frames (a list
/// never reset) no longer holds the judgement back.
const FEEDBACK_LOST_FRAMES: u64 = 600;
/// Frames between two looks at the card's budget.
const BUDGET_LOOK_FRAMES: u64 = 300;
/// Frames between two samples of the card's BLAS marks ([`Feedback`]) when
/// `LVINUX_HW_RT_FEEDBACK_STRIDE=1` (off by default: every build samples, as
/// before the cadence). `BLAS_KEEP_FRAMES = 120`, so every 4th frame delivers
/// 30 full samples inside the LRU's keep window while 75% of the `used_buf`
/// leases, readback copies and CPU scans are gone (ReTerry v0.9.0 `6161d06`
/// chose 4 and `cf00bba` moved it to 8 with 15 samples; this wave's A/B asks
/// for 4).
const FEEDBACK_FRAME_STRIDE: u64 = 4;

/// `LVINUX_HW_RT_FEEDBACK_ALWAYS` (off by default): sample the card's BLAS
/// marks at every TLAS build, as before the cadence, for an A/B of the stride
/// alone. (ReTerry v0.9.0 has no environment switch for this: its
/// `force_feedback` is armed by the live RT toggle's resume, which this tree
/// does not have.)
fn feedback_always() -> bool {
    let on = crate::asked_for!("LVINUX_HW_RT_FEEDBACK_ALWAYS");
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(on, "hwrt: TLAS BLAS-usage feedback at every build (LVINUX_HW_RT_FEEDBACK_ALWAYS)")
    });
    on
}

/// `LVINUX_HW_RT_FEEDBACK_STRIDE=1` (off by default): sample the card's BLAS
/// marks every [`FEEDBACK_FRAME_STRIDE`] frames instead of at every TLAS
/// build. Unset, [`feedback_period`] is 1 and every build samples, byte for
/// byte the pre-cadence behaviour.
fn feedback_stride_on() -> bool {
    let on = crate::asked_for!("LVINUX_HW_RT_FEEDBACK_STRIDE");
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            on,
            stride = FEEDBACK_FRAME_STRIDE,
            "hwrt: TLAS BLAS-usage feedback cadence (LVINUX_HW_RT_FEEDBACK_STRIDE)"
        )
    });
    on
}

/// The frames between two samples under `asked`
/// (`LVINUX_HW_RT_FEEDBACK_STRIDE`): every build (1) unless asked.
const fn feedback_period(asked: bool) -> u64 {
    if asked { FEEDBACK_FRAME_STRIDE } else { 1 }
}

/// Whether the TLAS build on `frame` samples the card's BLAS marks under
/// `asked` (`LVINUX_HW_RT_FEEDBACK_STRIDE`): every build unset, every
/// [`FEEDBACK_FRAME_STRIDE`]-th asked. The pre-cadence code sampled every
/// build; [`fast_remap`] and the false shape of [`fill_blas_table`] are only
/// reached when this returns `false`.
const fn samples_feedback(frame: u64, asked: bool) -> bool {
    frame.is_multiple_of(feedback_period(asked))
}

/// The BLAS budget for a card's local budget of `local` bytes (0: unknown).
fn blas_budget(local: u64) -> u64 {
    (local / 100 * BLAS_BUDGET_SHARE).clamp(BLAS_BUDGET_LEAST, BLAS_BUDGET_MOST)
}

/// BLAS memory since the start: made, and let go after the last fence that
/// could see it (all, and of those evicted).
#[derive(Default)]
struct Ledger {
    alive: AtomicU64,
    /// BLAS bytes freed past their fence — the figure the `hardware RT BLAS
    /// memory` line has always printed — and of those, evicted.
    freed: AtomicU64,
    freed_evicted: AtomicU64,
    /// Every buffer freed past its fence, by kind ([`kind_index`]): how many
    /// and their bytes. `freed` above stays the BLAS byte total it has always
    /// been; TLAS buffers are not in it (they were never in the ledger), and
    /// with `LVINUX_AS_POOL` on they are let go by the pool rather than the
    /// retire queue. The per-kind split is the plan's §5.2
    /// (`target/mapping-churn-plan.md`).
    freed_n: [AtomicU64; 2],
    freed_bytes: [AtomicU64; 2],
}

impl Ledger {
    /// One buffer of `kind` released past the fence that could see it.
    fn note_freed(&self, kind: AsKind, bytes: u64) {
        let i = kind_index(kind);
        self.freed_n[i].fetch_add(1, Ordering::Relaxed);
        self.freed_bytes[i].fetch_add(bytes, Ordering::Relaxed);
        if kind == AsKind::Blas {
            // The BLAS byte total: the only bytes this figure has ever held,
            // and what `BlasMemory::drop` is counted through.
            self.freed.fetch_add(bytes, Ordering::Relaxed);
        }
    }
}

static LEDGER: Ledger = Ledger {
    alive: AtomicU64::new(0),
    freed: AtomicU64::new(0),
    freed_evicted: AtomicU64::new(0),
    freed_n: [const { AtomicU64::new(0) }; 2],
    freed_bytes: [const { AtomicU64::new(0) }; 2],
};

/// The bytes of one BLAS, from its making until no holder is left: the
/// lookup table ([`HostAs`], retired past the fences at its drop) and every
/// TLAS or table in flight that may name it ([`BlasRefs`], retired likewise).
/// Counted freed at its drop, never before.
struct BlasMemory {
    bytes: u64,
    evicted: std::sync::atomic::AtomicBool,
    ledger: &'static Ledger,
}

impl BlasMemory {
    fn new(bytes: u64, ledger: &'static Ledger) -> Self {
        ledger.alive.fetch_add(bytes, Ordering::Relaxed);
        BlasMemory { bytes, evicted: std::sync::atomic::AtomicBool::new(false), ledger }
    }
}

impl Drop for BlasMemory {
    fn drop(&mut self) {
        self.ledger.alive.fetch_sub(self.bytes, Ordering::Relaxed);
        // (`note_freed` adds the BLAS byte total `freed` too, and the
        // per-kind count and bytes.)
        self.ledger.note_freed(AsKind::Blas, self.bytes);
        if self.evicted.load(Ordering::Relaxed) {
            self.ledger.freed_evicted.fetch_add(self.bytes, Ordering::Relaxed);
        }
    }
}

/// A BLAS of the lookup table as the eviction sees it: its console keys
/// (copies share one structure) and bytes.
struct LiveBlas {
    keys: Vec<u64>,
    bytes: u64,
}

/// What a BLAS at one destination was built from, for
/// [`skip_unchanged_blas`]: the request, and the revision of every shadow
/// copy each of its input ranges was read from ([`stamps_of`]).
#[derive(Clone)]
struct BlasKey {
    request: OwnedBuild,
    /// `(address, len)` of every title-buffer range the build consumed.
    ranges: Vec<(u64, u64)>,
    /// One stamp a range, from the same shadow copy at build time.
    stamps: Vec<u64>,
}

/// What a submitted build applies to the reuse key at its destination: the
/// key it was built from ([`BlasKey`]), a removal when its request cannot be
/// keyed ([`request_keyable`]), or nothing when the switch is off. Carried
/// from the recording to the list's submission ([`ReadyBlas`],
/// [`HwRtManager::emit_blas_wave`]): a key installed as the build is recorded
/// would let another list's identical request skip a structure the build has
/// not produced — and may never, if the recording is reset unsubmitted.
enum LruKey {
    /// Both switches off: no key is kept at all.
    Off,
    /// The structure this build leaves at the destination is the key's.
    Set(BlasKey),
    /// The request cannot be keyed: no key describes what the build leaves.
    Clear,
}

/// Applies `action` for `dest_va`, where `ours` says the lookup table still
/// names the very structure the build was recorded into. Another entry there
/// means the destination was allocated anew after the recording and this
/// build wrote a buffer that no longer lives at the address: its key is left
/// to the submissions of the builds that do.
fn apply_key(lru: &mut BlasLru, dest_va: u64, ours: bool, action: LruKey) {
    if !ours {
        return;
    }
    match action {
        LruKey::Off => {}
        LruKey::Set(key) => {
            lru.built.insert(dest_va, key);
        }
        LruKey::Clear => {
            lru.built.remove(&dest_va);
        }
    }
}

/// The reuse key a build leaves at its destination, when it can be keyed and
/// accounts for every input. A geometry the build gave inactive was not read
/// from the key's bytes — `ranges` omit it — so the build is not the key's
/// and keeps none (`all_given` false), exactly as its rehydrate is dropped.
/// Without that, a build that refused a geometry under a transient failure
/// would carry a key over the ranges it did read: a later demote re-runs
/// preparation, the failure is gone, the geometry is given, and
/// `unchanged_stamps` passes because the bytes it now reads were never in
/// `ranges` — the rebuild would replace the live structure with content the
/// title's last build did not produce, and clear the key so nothing repairs
/// it.
fn build_key(keyed: bool, all_given: bool, request: &OwnedBuild, ranges: &[(u64, u64)]) -> Option<BlasKey> {
    if !keyed || !all_given {
        return None;
    }
    stamps_of(ranges).map(|stamps| BlasKey { request: request.clone(), ranges: ranges.to_vec(), stamps })
}

/// When each BLAS was last named or asked for, the title's last request for
/// each (what it is built again from), and those evicted.
struct BlasLru {
    keep: u64,
    last: HashMap<u64, u64>,
    recipes: HashMap<u64, OwnedBuild>,
    evicted: HashMap<u64, OwnedBuild>,
    /// What the structure at each destination was last built from, while its
    /// inputs are unchanged ([`skip_unchanged_blas`]).
    built: HashMap<u64, BlasKey>,
    /// TLAS builds whose marks have not come back: stamp, frame.
    in_flight: std::collections::BTreeMap<u32, u64>,
    stamp: u32,
    /// Evicted BLASes an instance named: to build again.
    wanted: Vec<u64>,
    /// Queued to be built again; counted when given.
    rebuilding: std::collections::HashSet<u64>,
}

impl BlasLru {
    fn new(keep: u64) -> Self {
        BlasLru {
            keep,
            last: HashMap::new(),
            recipes: HashMap::new(),
            evicted: HashMap::new(),
            built: HashMap::new(),
            in_flight: std::collections::BTreeMap::new(),
            stamp: 0,
            wanted: Vec::new(),
            rebuilding: std::collections::HashSet::new(),
        }
    }

    /// The title asked for `b` at `frame`: in use, and its request is what
    /// it is built again from (a full build: no update, no postbuild).
    fn asked(&mut self, b: &OwnedBuild, frame: u64) {
        let key = b.dest_va;
        self.last.insert(key, frame);
        self.evicted.remove(&key);
        let mut recipe = b.clone();
        recipe.flags &= !(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32);
        recipe.source_va = 0;
        recipe.postbuild = Vec::new();
        self.recipes.insert(key, recipe);
    }

    /// `dest` is a copy of `src` at `frame`.
    fn copied(&mut self, dest: u64, src: u64, frame: u64) {
        // The structure at `dest` is `src`'s, not a build of its own.
        self.built.remove(&dest);
        let recipe = self.recipes.get(&src).or_else(|| self.evicted.get(&src)).cloned();
        self.evicted.remove(&dest);
        match recipe {
            Some(mut r) => {
                r.dest_va = dest;
                self.recipes.insert(dest, r);
            }
            None => {
                self.recipes.remove(&dest);
            }
        }
        self.last.insert(dest, frame);
    }

    /// Forgets the BLASes `gone` names (the title freed their memory).
    fn forget(&mut self, gone: impl Fn(u64) -> bool) {
        self.last.retain(|&k, _| !gone(k));
        self.recipes.retain(|&k, _| !gone(k));
        self.evicted.retain(|&k, _| !gone(k));
        self.built.retain(|&k, _| !gone(k));
        self.rebuilding.retain(|&k| !gone(k));
        self.wanted.retain(|&k| !gone(k));
    }

    /// A TLAS built at `frame` whose marks will come back: its stamp
    /// (never 0, never one in flight).
    fn submit(&mut self, frame: u64) -> u32 {
        loop {
            self.stamp = self.stamp.wrapping_add(1);
            if self.stamp != 0 && !self.in_flight.contains_key(&self.stamp) {
                break;
            }
        }
        self.in_flight.insert(self.stamp, frame);
        self.stamp
    }

    /// The marks of TLAS `stamp` came back: the instances named `used`.
    fn complete(&mut self, stamp: u32, used: impl IntoIterator<Item = u64>) {
        let Some(frame) = self.in_flight.remove(&stamp) else { return };
        self.named(frame, used);
    }

    /// The BLASes `keys` were named at `frame`: in use now, and one evicted
    /// is queued to be built again when the budget next rolls
    /// ([`Self::take_wanted`]). A completed feedback pass gives what the
    /// card marked; a top level the content skip leaves in place gives the
    /// BLASes its last table names again — it uploads no table and reads
    /// back no marks, so without this its instances would age out of the
    /// LRU ([`Self::victims`]) while every frame still traces them.
    fn named(&mut self, frame: u64, keys: impl IntoIterator<Item = u64>) {
        for key in keys {
            if key == 0 {
                continue;
            }
            let last = self.last.entry(key).or_insert(frame);
            *last = (*last).max(frame);
            if self.evicted.contains_key(&key) && !self.rebuilding.contains(&key) && !self.wanted.contains(&key) {
                self.wanted.push(key);
            }
        }
    }

    /// The newest frame up to which every TLAS's marks are known: nothing
    /// is judged on a frame whose TLASes are still in flight.
    fn horizon(&mut self, now: u64) -> u64 {
        self.in_flight.retain(|_, &mut f| f.saturating_add(FEEDBACK_LOST_FRAMES) > now);
        self.in_flight.values().copied().min().map_or(now, |f| f.min(now))
    }

    /// The BLASes of `live` to evict to free `excess` bytes, least recently
    /// used first: only those with a recipe, not `skip`ped, and named by no
    /// TLAS for [`Self::keep`] frames before the horizon.
    fn victims(&mut self, now: u64, live: &[LiveBlas], excess: u64, most: usize, skip: impl Fn(u64) -> bool) -> Vec<usize> {
        let horizon = self.horizon(now);
        let mut old: Vec<(u64, usize)> = live
            .iter()
            .enumerate()
            .filter(|(_, b)| !b.keys.is_empty())
            .filter(|(_, b)| b.keys.iter().all(|k| self.recipes.contains_key(k) && !skip(*k)))
            .filter_map(|(i, b)| {
                let last = b.keys.iter().map(|k| self.last.get(k).copied().unwrap_or(0)).max().unwrap_or(0);
                (last.saturating_add(self.keep) <= horizon).then_some((last, i))
            })
            .collect();
        old.sort_unstable();
        let mut out = Vec::new();
        let mut freed = 0u64;
        for (_, i) in old {
            if freed >= excess || out.len() >= most {
                break;
            }
            freed = freed.saturating_add(live[i].bytes);
            out.push(i);
        }
        out
    }

    /// The demote candidates at `frame`: the reuse keys of structures whose
    /// last submitted build was updatable and whose last request or naming is
    /// at least `frames` frames old, longest idle first, `budget` input bytes
    /// at most and one at least. `skip` names destinations already waiting.
    /// Each carries its destination, the `last` use the due test saw, and the
    /// key its build recorded (the request that build used and the stamps of
    /// its input copies), so the execution can prove the address has not
    /// been asked for, named, copied or built again since the selection
    /// before issuing the rebuild ([`demote_unchanged`]).
    fn demote_candidates(
        &self,
        frame: u64,
        frames: u64,
        budget: u64,
        skip: &std::collections::HashSet<u64>,
    ) -> Vec<(u64, u64, BlasKey)> {
        let idle: Vec<(u64, u64, u64)> = self
            .built
            .iter()
            .filter(|(key, _)| !skip.contains(key))
            .filter_map(|(&key, built)| {
                let last = self.last.get(&key).copied().unwrap_or(0);
                demote_due(built.request.flags, last, frame, frames)
                    .then_some((key, input_bytes(&built.request), last))
            })
            .collect();
        demote_pick(idle, budget)
            .into_iter()
            .filter_map(|key| {
                let last = self.last.get(&key).copied().unwrap_or(0);
                self.built.get(&key).map(|built| (key, last, built.clone()))
            })
            .collect()
    }

    /// `key` was evicted: kept to be built again when named.
    fn evict(&mut self, key: u64) {
        self.built.remove(&key);
        if let Some(recipe) = self.recipes.remove(&key) {
            self.evicted.insert(key, recipe);
        }
    }

    /// The evicted BLASes named since, with what to build them from.
    fn take_wanted(&mut self) -> Vec<(u64, OwnedBuild)> {
        let wanted = std::mem::take(&mut self.wanted);
        let mut out = Vec::with_capacity(wanted.len());
        for key in wanted {
            if let Some(recipe) = self.evicted.remove(&key) {
                self.rebuilding.insert(key);
                self.recipes.insert(key, recipe.clone());
                out.push((key, recipe));
            }
        }
        out
    }
}

/// The eviction, since the start: 0 BLASes evicted, 1 their bytes, 2 built
/// again after eviction, 3 named again after eviction, 4 the budget (bytes),
/// 5 TLAS marks read, 6 lost (a list dropped unread).
static LRU: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The card's marks of the BLASes a TLAS's instances named
/// ([`REMAP_HLSL`]'s `g_used`, a `u32` per table slot equal to `stamp`
/// where found), copied into `readback`. Held by the list
/// ([`HostList::hold`]): read when it is reset after its last execution.
struct Feedback {
    stamp: u32,
    cap: u32,
    readback: Option<ID3D12Resource>,
    bucket: u64,
    /// The table the list was given at submission ([`BlasRefs::active_slots`]).
    table: Arc<Mutex<Option<Arc<BlasRefs>>>>,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Feedback {}

/// Fast path for [`Feedback`]: the keys of the populated `(slot, key)` pairs
/// the card marked with `stamp`, without walking the table's empty slots
/// (ReTerry v0.9.0 `6161d06`, `hwrt.rs:2024`).
fn marked_active(marks: &[u32], stamp: u32, active: &[(u32, u64)]) -> Vec<u64> {
    let mut out = Vec::new();
    for &(slot, key) in active {
        if marks.get(slot as usize).copied() == Some(stamp) {
            out.push(key);
        }
    }
    out
}

/// [`marked_active`] over the whole table, for the test that checks the fast
/// path against a full scan.
#[cfg(test)]
fn marked(marks: &[u32], stamp: u32, slots: &[u64]) -> Vec<u64> {
    marks
        .iter()
        .zip(slots)
        .filter(|&(&m, &k)| m == stamp && k != 0)
        .map(|(_, &k)| k)
        .collect()
}

impl Drop for Feedback {
    fn drop(&mut self) {
        let Some(mgr) = manager() else { return };
        let table = self.table.lock().unwrap_or_else(|e| e.into_inner()).take();
        let mut used = Vec::new();
        if let (Some(rb), Some(table)) = (&self.readback, &table) {
            let n = (self.cap as usize).min(table.cap);
            let mut ptr = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: n * 4 };
            // SAFETY: a readback buffer of at least `cap` words, the list
            // that copied into it reset after its last execution.
            if unsafe { rb.Map(0, Some(&range), Some(&mut ptr)) }.is_ok() && !ptr.is_null() {
                // SAFETY: mapped above, `n` words.
                let marks = unsafe { std::slice::from_raw_parts(ptr.cast::<u32>(), n) };
                used = marked_active(marks, self.stamp, &table.active_slots);
                // SAFETY: mapped above; nothing written.
                unsafe { rb.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
                LRU[5].fetch_add(1, Ordering::Relaxed);
            }
        } else {
            LRU[6].fetch_add(1, Ordering::Relaxed);
        }
        mgr.lru.lock().unwrap_or_else(|e| e.into_inner()).complete(self.stamp, used);
        drop(table);
        if let Some(rb) = self.readback.take() {
            // Readback spares keep the full cap: the over-budget trim follows
            // the card's local budget and the lease pool's spares (plan §4.2(a)).
            let (now, idle) = (lease_now_ms(), lease_idle_ms());
            let let_go = mgr
                .readbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .give(self.bucket, rb, LEASE_SPARE, now, idle);
            for over in let_go {
                retire_resource(over);
            }
        }
    }
}

/// The sanitised copies of one BLAS batch: pieces of [`LeasePool`] filled in
/// turn, 16-byte aligned.
#[derive(Default)]
struct Work {
    /// The piece being filled: its buffer, GPU address and size.
    piece: Option<(ID3D12Resource, u64, u64)>,
    used: u64,
    /// The pieces written since the last flush: made readable by the builds
    /// (`NON_PIXEL_SHADER_RESOURCE`) before them, unordered access again
    /// after.
    touched: Vec<ID3D12Resource>,
    /// Currently bound `SANITIZE_HLSL` pipeline on this list (`0` = none,
    /// `1` = `clamp_ib`, `2` = `copy_vb`), avoiding redundant root-signature
    /// and PSO binds across consecutive sanitize dispatches in one BLAS batch
    /// (ReTerry `7645e47`, v0.9.0 `hwrt.rs:2082`). Reset when a batch is
    /// flushed ([`HwRtManager::flush_blas_batch`]).
    sanitize_pso: u8,
}

/// One region of a BLAS batch's staging bytes whose contents come from title
/// memory: reserved at translation — 16-byte aligned and zeroed — and
/// decoded into the upload buffer as the list is submitted
/// (`LVINUX_HW_RT_LATE_READ`). Translation can run before the submissions
/// that write that memory have executed, so decoding there can bake
/// last-submitted or mid-rewrite bytes into a structure; this fill runs with
/// the list's other submission-time steps, before the list is executed.
struct LateFill {
    /// Byte offset of the region in the batch's staging block.
    offset: u64,
    /// Bytes reserved there: the most the decode may write.
    reserved: usize,
    source: LateSource,
    /// A meshlet decode with [`meshlet_check`]: where the fill puts the
    /// stamp of the bytes it read when the list is submitted (0 if it could
    /// not), the content of the refit topology ([`late_topology`]).
    stamp: Option<Arc<AtomicU64>>,
}

/// What a [`LateFill`] decodes from title memory.
enum LateSource {
    /// `vcount` positions, 12 bytes each, from the title's 24-24-16
    /// quantized buffer and the header at `vb_va - 0x20`.
    Quant24 { vb_va: u64, vcount: u32, stride: u64 },
    /// Up to `icount / 3` triangles, 6 bytes each (`u16` x3), from the
    /// title's meshlet index buffer; the triangles past its packed count
    /// stay `0,0,0`.
    Meshlet { ib_va: u64, icount: u32, vertex_count: u32, flip_winding: bool },
}

impl LateFill {
    /// Decodes this region into `dst`, the start of the staging block
    /// already copied into its upload buffer: the bytes the decode wrote,
    /// with the rest of the region left as it was (zeros). A decode that
    /// cannot read the title's memory leaves the region zeroed — every
    /// vertex at the origin, every triangle `0,0,0` — rather than leaving
    /// the geometry out, which only translation could do.
    ///
    /// # Safety
    /// `dst` must point at the staging block's first byte, and
    /// `offset + reserved` must lie inside it (the caller reserved both).
    unsafe fn fill(&self, dst: *mut u8) {
        let mut bytes = Vec::new();
        match self.source {
            LateSource::Quant24 { vb_va, vcount, stride } => {
                match decode_title_quant24_vb(vb_va, vcount, stride, &mut bytes) {
                    Some((_, bias, scale, swizzle, first_pos, extrema)) => {
                        STATS[15].fetch_add(u64::from(vcount) * 12, Ordering::Relaxed);
                        note_decoded(vb_va, extrema);
                        let qn = STATS[8].fetch_add(1, Ordering::Relaxed);
                        if qn < 6 {
                            tracing::debug!(
                                idx = qn,
                                vcount,
                                swizzle,
                                bias = ?bias,
                                scale = ?scale,
                                v0 = ?first_pos,
                                "hwrt: decoded the title's quant24 3D vertex buffer as the list was submitted"
                            );
                        }
                    }
                    None => {
                        static BAD: AtomicU64 = AtomicU64::new(0);
                        if BAD.fetch_add(1, Ordering::Relaxed) < 8 {
                            tracing::warn!(
                                vb = format_args!("{vb_va:#x}"),
                                vcount,
                                "hwrt: could not decode the title's quant24 VB at submission; its vertices stay 0,0,0 (LVINUX_HW_RT_LATE_READ)"
                            );
                        }
                    }
                }
            }
            LateSource::Meshlet { ib_va, icount, vertex_count, flip_winding } => {
                // The stamp is taken with the decode, over the same bytes:
                // a refit must find it the same ([`late_topology`]). A fill
                // that cannot decode (or stamp) leaves 0, and the geometry's
                // build is forced rather than refitted from a stale address.
                match decode_title_meshlet_ib(
                    ib_va,
                    icount,
                    vertex_count,
                    flip_winding,
                    self.stamp.is_some(),
                    &mut bytes,
                ) {
                    Some((_, n, _, stamp)) => {
                        if let Some(slot) = &self.stamp {
                            slot.store(stamp, Ordering::Relaxed);
                        }
                        STATS[9].fetch_add(1, Ordering::Relaxed);
                        STATS[15].fetch_add(u64::from(n) * 2, Ordering::Relaxed);
                    }
                    None => {
                        if let Some(slot) = &self.stamp {
                            slot.store(0, Ordering::Relaxed);
                        }
                        static BAD: AtomicU64 = AtomicU64::new(0);
                        if BAD.fetch_add(1, Ordering::Relaxed) < 8 {
                            tracing::warn!(
                                ib = format_args!("{ib_va:#x}"),
                                icount,
                                "hwrt: could not decode the title's meshlet IB at submission; its triangles stay 0,0,0 (LVINUX_HW_RT_LATE_READ)"
                            );
                        }
                    }
                }
            }
        }
        if bytes.len() > self.reserved {
            static OVER: AtomicU64 = AtomicU64::new(0);
            if OVER.fetch_add(1, Ordering::Relaxed) < 4 {
                tracing::warn!(
                    bytes = bytes.len(),
                    reserved = self.reserved,
                    "hwrt: a late decode wrote past its reservation; the rest is dropped"
                );
            }
        }
        let written = bytes.len().min(self.reserved);
        // SAFETY: the caller reserved `offset + reserved` bytes of `dst`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(self.offset as usize), written);
        }
    }
}

/// Reserves `bytes` at the end of `stage`, 16-byte aligned and zeroed: the
/// place a translation-time decode would have appended to. The reservation
/// is fallible, as `bytes` comes from a title count: bytes that cannot be had
/// answer `None` rather than aborting the process.
fn reserve_stage(stage: &mut Vec<u8>, bytes: u64) -> Option<u64> {
    let bytes = usize::try_from(bytes).ok()?;
    let off = align_stage(stage);
    stage.try_reserve(bytes).ok()?;
    stage.resize(stage.len().checked_add(bytes)?, 0);
    Some(off)
}

/// The late-read form of [`decode_title_quant24_vb`]
/// (`LVINUX_HW_RT_LATE_READ`): reserves `vcount` positions of 12 bytes in
/// `stage` from the title's structural count and answers where they go and
/// what fills them at submission. The header's bias, scale and swizzle and
/// the vertices are not read here. A count above [`SANITIZE_MOST`] is
/// refused, mirroring the sanitising plain path's bound.
fn stage_quant24_late(stage: &mut Vec<u8>, vb_va: u64, vcount: u32, stride: u64) -> Option<(u64, LateFill)> {
    // The plain path's sanitising vertex copy is given at most
    // `SANITIZE_MOST` vertices; refusing the same here keeps a bogus count
    // from reserving gigabytes.
    if vcount > SANITIZE_MOST {
        return None;
    }
    let bytes = u64::from(vcount).checked_mul(12)?;
    let offset = reserve_stage(stage, bytes)?;
    Some((
        offset,
        LateFill {
            offset,
            reserved: usize::try_from(bytes).ok()?,
            source: LateSource::Quant24 { vb_va, vcount, stride },
            stamp: None,
        },
    ))
}

/// The late-read form of [`decode_title_meshlet_ib`]
/// (`LVINUX_HW_RT_LATE_READ`): reserves `icount / 3` triangles of 6 bytes in
/// `stage` from the title's structural count and answers where they go and
/// what fills them at submission. The header words, packed triangles and
/// vertex indices are not read here; the triangles past the buffer's packed
/// count keep their reserved `0,0,0`. A triangle count above [`SANITIZE_MOST`]
/// is refused, as on the decoding path.
fn stage_meshlet_late(
    stage: &mut Vec<u8>,
    ib_va: u64,
    icount: u32,
    vertex_count: u32,
    flip_winding: bool,
    need_stamp: bool,
) -> Option<(u64, LateFill)> {
    // The decoding path refuses `tris > SANITIZE_MOST`; refusing the same
    // here keeps a bogus count from reserving gigabytes.
    if icount / 3 > SANITIZE_MOST {
        return None;
    }
    let bytes = u64::from(icount / 3).checked_mul(6)?;
    let offset = reserve_stage(stage, bytes)?;
    Some((
        offset,
        LateFill {
            offset,
            reserved: usize::try_from(bytes).ok()?,
            source: LateSource::Meshlet { ib_va, icount, vertex_count, flip_winding },
            stamp: need_stamp.then(|| Arc::new(AtomicU64::new(0))),
        },
    ))
}

// ---------------------------------------------------------------------------
// Per-frame budget of BLAS work (#3706)
// ---------------------------------------------------------------------------

// #3706 (RTX 5070 Ti, 235 s): hitches of 0.46-3.7 s walking into newly
// streamed areas, with 14,763 builds and 2,319 rehydrates (11.3 s of CPU
// preparation); a 4070 Ti SUPER lost the device within 120 s. Thousands of
// builds in one submission can pass Windows' 2 s TDR. What a frame gives the
// card is bounded; the rest waits, in order of first request, for the next
// frames, and instances naming a structure that waits are masked (0) in the
// TLAS meanwhile.

/// Builds and rehydrates given per frame, at most. At least one is always
/// given, whatever its size, so nothing waits for ever.
const BUILDS_PER_FRAME: u32 = 256;
/// Bytes of their inputs (indices, vertices, boxes) per frame, at most.
const BUILD_BYTES_PER_FRAME: u64 = 64 << 20;
/// Refits per frame, at most: cheap each, but thousands still add up.
const REFITS_PER_FRAME: u32 = 2048;
/// One chunk of BLAS work (its own DRED marker): builds and input bytes.
const CHUNK_BUILDS: usize = 64;
const CHUNK_BYTES: u64 = 16 << 20;

/// What a BLAS request costs: builds and rehydrates share one budget.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BlasJob {
    Build,
    Rehydrate,
    Refit,
}

#[derive(Clone, Copy, Debug)]
struct Caps {
    builds: u32,
    bytes: u64,
    refits: u32,
}

const CAPS: Caps = Caps { builds: BUILDS_PER_FRAME, bytes: BUILD_BYTES_PER_FRAME, refits: REFITS_PER_FRAME };

/// Builds and rehydrates given per frame once `LVINUX_HW_RT_CONTENT_SKIP=1`
/// arms the governor: AMD-4K `d663734`'s `DEFAULT_MAX_BLAS_PER_FRAME = 24`
/// (`rtas.rs:95`). Our default is 256 (#3706); the switch trades a longer
/// masked window, and less time under the building thread's `as_map` write
/// lock, for smaller bursts.
const GOVERNED_BUILDS_PER_FRAME: u32 = 24;

/// The caps `mode` runs with: the governor's 24 builds a frame only with
/// the switch fully on; bytes and refits are the same in every mode.
const fn caps_for(mode: ContentSkip) -> Caps {
    if matches!(mode, ContentSkip::On) {
        Caps { builds: GOVERNED_BUILDS_PER_FRAME, ..CAPS }
    } else {
        CAPS
    }
}

/// [`caps_for`] for the mode read once ([`content_skip`]).
fn frame_caps() -> Caps {
    caps_for(content_skip())
}

/// `LVINUX_HW_RT_CONTENT_SKIP`'s counts since the start: 0 top-level builds
/// skipped, 1 that `report` would have skipped, 2 skip decisions rejected,
/// 3 BLAS requests deferred by the governor's cap.
static CSKIP: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// What the current frame has given so far.
#[derive(Debug)]
struct Budget {
    caps: Caps,
    frame: u64,
    builds: u32,
    bytes: u64,
    refits: u32,
    deferred: u32,
}

impl Budget {
    fn new(caps: Caps) -> Self {
        Budget { caps, frame: u64::MAX, builds: 0, bytes: 0, refits: 0, deferred: 0 }
    }

    /// At `frame`: a new one starts afresh. The builds and deferrals of the
    /// frame that ended.
    fn roll(&mut self, frame: u64) -> Option<(u32, u32)> {
        if frame == self.frame {
            return None;
        }
        let ended = (self.frame != u64::MAX).then_some((self.builds, self.deferred));
        *self = Budget { frame, ..Budget::new(self.caps) };
        ended
    }

    /// Whether `job` of `bytes` of inputs fits, counted if so.
    fn admit(&mut self, job: BlasJob, bytes: u64) -> bool {
        let fits = match job {
            BlasJob::Refit => self.refits < self.caps.refits,
            _ => {
                self.builds == 0
                    || (self.builds < self.caps.builds && self.bytes.saturating_add(bytes) <= self.caps.bytes)
            }
        };
        if fits {
            self.force(job, bytes);
        }
        fits
    }

    /// Counted whether it fits or not.
    fn force(&mut self, job: BlasJob, bytes: u64) {
        if job == BlasJob::Refit {
            self.refits += 1;
        } else {
            self.builds += 1;
            self.bytes = self.bytes.saturating_add(bytes);
        }
    }
}

struct Waiting<T> {
    item: T,
    job: BlasJob,
    bytes: u64,
}

/// Requests waiting for a later frame, by destination, in order of first
/// request.
struct Backlog<T> {
    order: std::collections::VecDeque<u64>,
    items: HashMap<u64, Waiting<T>>,
}

impl<T> Backlog<T> {
    fn new() -> Self {
        Backlog { order: std::collections::VecDeque::new(), items: HashMap::new() }
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn contains(&self, key: u64) -> bool {
        self.items.contains_key(&key)
    }

    fn keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.order.iter().copied()
    }

    /// `item` waits; a newer request for the same destination replaces what
    /// waits there, at its first place. Whether it is new.
    fn push(&mut self, key: u64, item: T, job: BlasJob, bytes: u64) -> bool {
        if let Some(w) = self.items.get_mut(&key) {
            *w = Waiting { item, job, bytes };
            return false;
        }
        self.order.push_back(key);
        self.items.insert(key, Waiting { item, job, bytes });
        true
    }

    fn remove(&mut self, key: u64) -> Option<(T, BlasJob, u64)> {
        let w = self.items.remove(&key)?;
        self.order.retain(|&k| k != key);
        Some((w.item, w.job, w.bytes))
    }

    /// Those that `budget` admits, oldest first. Builds (with rehydrates) and
    /// refits each stop at their first refused: none passes one older.
    fn take(&mut self, budget: &mut Budget) -> Vec<(u64, T, BlasJob)> {
        let mut out = Vec::new();
        let (mut builds_stopped, mut refits_stopped) = (false, false);
        let mut kept = std::collections::VecDeque::with_capacity(self.order.len());
        while let Some(key) = self.order.pop_front() {
            if builds_stopped && refits_stopped {
                kept.push_back(key);
                continue;
            }
            let (job, bytes) = match self.items.get(&key) {
                Some(w) => (w.job, w.bytes),
                None => continue,
            };
            let stopped = if job == BlasJob::Refit { &mut refits_stopped } else { &mut builds_stopped };
            if !*stopped && budget.admit(job, bytes) {
                if let Some(w) = self.items.remove(&key) {
                    out.push((key, w.item, job));
                }
            } else {
                *stopped = true;
                kept.push_back(key);
            }
        }
        self.order = kept;
        out
    }

    /// Keeps those whose destination `keep` says; how many went.
    fn retain(&mut self, keep: impl Fn(u64) -> bool) -> usize {
        let before = self.items.len();
        self.items.retain(|&k, _| keep(k));
        let items = &self.items;
        self.order.retain(|k| items.contains_key(k));
        before - self.items.len()
    }
}

/// `items` (their input bytes, in order) cut into chunks of at most `most`
/// and `most_bytes` (one alone may pass `most_bytes`).
fn chunks(bytes: &[u64], most: usize, most_bytes: u64) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut sum) = (0usize, 0u64);
    for (i, &b) in bytes.iter().enumerate() {
        if i > start && (i - start >= most || sum.saturating_add(b) > most_bytes) {
            out.push(start..i);
            start = i;
            sum = 0;
        }
        sum = sum.saturating_add(b);
    }
    if start < bytes.len() {
        out.push(start..bytes.len());
    }
    out
}

/// Bytes a BLAS request reads: its indices, vertices and boxes.
fn input_bytes(b: &OwnedBuild) -> u64 {
    b.geometries
        .iter()
        .map(|g| match *g {
            OwnedGeometry::Triangles { index_format, index_count, vertex_format, vertex_count, vertex_stride, .. } => {
                let index = match pc_index_format(index_format) {
                    DXGI_FORMAT_R16_UINT => 2,
                    _ => 4,
                };
                let stride = if vertex_format == TITLE_QUANT24_VFMT { 12 } else { (vertex_stride & 0x7FFF).max(12) };
                u64::from(index_count)
                    .saturating_mul(index)
                    .saturating_add(u64::from(vertex_count).saturating_mul(stride))
            }
            OwnedGeometry::Aabbs { count, stride, .. } => count.saturating_mul(stride.max(24)),
        })
        .fold(0u64, u64::saturating_add)
}

/// The waiting requests and the frame's budget.
struct BlasQueue {
    budget: Budget,
    waiting: Backlog<OwnedBuild>,
    /// The demote each waiting rebuild is ([`DemoteCheck`]), by destination:
    /// revalidated when it is executed ([`HwRtManager::execute_demotes`]), as
    /// the proof it was selected on is a frame old by then. An entry is
    /// dropped wherever its waiting item is replaced or removed
    /// ([`Self::forget`] for the title freeing the address).
    demotes: HashMap<u64, DemoteCheck>,
}

impl BlasQueue {
    /// The waiting requests and the demote checks at the destinations `gone`
    /// names go together, as the title frees them: a check left behind would
    /// attach to a later request that waits at the same address and have that
    /// request abandoned as a stale demote when it is taken
    /// ([`HwRtManager::blas_work`], [`HwRtManager::execute_demotes`]). The
    /// waiting entries removed.
    fn forget(&mut self, gone: impl Fn(u64) -> bool) -> usize {
        self.demotes.retain(|&va, _| !gone(va));
        self.waiting.retain(|va| !gone(va))
    }
}

/// The budget, since the start: 0 builds deferred, 1 rehydrates deferred,
/// 2 refits deferred, 3 frames that began with requests waiting, 4 chunks,
/// 5 given past the budget (with postbuild info, or a copy's source); since
/// the last line: 6 the most builds and rehydrates a frame gave, 7 the most
/// a frame deferred, 8 the most waiting at once; 9 instances masked for a
/// BLAS not built yet at the last line (the card's count), 10 builds and
/// refits skipped unchanged.
static BUDGET: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// The remap table ([`REMAP_HLSL`]) of `cap` (a power of two) slots: `live`
/// (console BLAS, host BLAS) by linear probing, those in `waiting` with host
/// address 0 (the shader masks their instances: a brief miss, never a stale
/// structure). The places in `live` of the BLASes the table names.
fn table_entries(cap: u32, live: &[(u64, u64)], waiting: &std::collections::HashSet<u64>) -> (Vec<[u64; 2]>, Vec<usize>) {
    let mut entries = vec![[0u64, 0u64]; cap as usize];
    let mask = (cap - 1) as usize;
    let limit = (cap as usize * 3) / 4;
    let mut inserted = 0usize;
    let mut named = Vec::new();
    let mut put = |entries: &mut Vec<[u64; 2]>, key: u64, host: u64| -> bool {
        if inserted >= limit {
            return false;
        }
        let mut slot = (hash_u64(key) as usize) & mask;
        for _ in 0..64 {
            if entries[slot][0] == 0 {
                entries[slot] = [key, host];
                inserted += 1;
                return true;
            }
            slot = (slot + 1) & mask;
        }
        false
    };
    for (i, &(key, host)) in live.iter().enumerate() {
        if key == 0 {
            continue;
        }
        if waiting.contains(&key) {
            put(&mut entries, key, 0);
        } else if put(&mut entries, key, host) {
            named.push(i);
        }
    }
    if !waiting.is_empty() {
        let known: std::collections::HashSet<u64> = live.iter().map(|&(k, _)| k).collect();
        for &key in waiting {
            if key != 0 && !known.contains(&key) {
                put(&mut entries, key, 0);
            }
        }
    }
    (entries, named)
}

/// What [`REMAP_HLSL`] finds for console BLAS `key` in `entries`.
#[cfg(test)]
#[derive(PartialEq, Eq, Debug)]
enum Remap {
    Host(u64),
    NotReady,
    Missing,
}

#[cfg(test)]
fn remap_lookup(entries: &[[u64; 2]], key: u64) -> Remap {
    let mask = entries.len() - 1;
    let slot = (hash_u64(key) as usize) & mask;
    for step in 0..64 {
        let e = entries[(slot + step) & mask];
        if e[0] == 0 {
            break;
        }
        if e[0] == key {
            return if e[1] != 0 { Remap::Host(e[1]) } else { Remap::NotReady };
        }
    }
    Remap::Missing
}

// ---------------------------------------------------------------------------
// GPU instance-VA remap compute shader (`console_blas_va -> host_blas_va`)
// ---------------------------------------------------------------------------

/// Remaps `D3D12_RAYTRACING_INSTANCE_DESC::AccelerationStructure` (+0x38)
/// from console BLAS GPU VA to host DXR BLAS GPU VA via a power-of-2 linear
/// probing hash table. Missing/zero BLASes get `InstanceMask = 0` and VA = 0
/// so hardware traversal cleanly skips them without page faulting.
const REMAP_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=5, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2)"

cbuffer Params : register(b0) {
    uint num_instances;
    uint table_mask;
    uint src_bias;
    // This build's mark (never 0) in `g_used`, a word per table slot.
    uint stamp;
    // 0 on most builds: the `g_stats` counts only matter on the frames whose
    // line is logged (`STATS[2] <= 5` or every 600th, `execute_build`).
    uint record_stats;
};
ByteAddressBuffer g_src : register(t0);
ByteAddressBuffer g_table : register(t1);
RWByteAddressBuffer g_dst : register(u0);
RWByteAddressBuffer g_stats : register(u1);
RWByteAddressBuffer g_used : register(u2);

uint hash_u64(uint lo, uint hi) {
    uint h = lo ^ (hi * 0x9e3779b9u);
    h ^= h >> 16;
    h *= 0x85ebca6bu;
    h ^= h >> 13;
    h *= 0xc2b2ae35u;
    h ^= h >> 16;
    return h;
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void remap(uint3 tid : SV_DispatchThreadID) {
    uint idx = tid.x;
    // Outside the bound lanes too: `WaveActiveCountBits` below counts them.
    bool found = false;
    if (idx < num_instances) {
        uint src_off = src_bias + idx * 64;
        uint dst_off = idx * 64;

        uint4 d0 = g_src.Load4(src_off + 0);
        uint4 d1 = g_src.Load4(src_off + 16);
        uint4 d2 = g_src.Load4(src_off + 32);
        uint4 d3 = g_src.Load4(src_off + 48);

        uint c_lo = d3.z;
        uint c_hi = d3.w;
        uint h_lo = 0;
        uint h_hi = 0;
        bool not_ready = false;

        if ((c_lo | c_hi) != 0) {
            uint slot = hash_u64(c_lo, c_hi) & table_mask;
            // Probe up to 64 slots. `table_entries` stops inserting once the
            // table is three quarters full, and a key past that (or in a
            // 64-slot cluster) is left out: its instance is masked below.
            [loop]
            for (uint step = 0; step < 64; ++step) {
                uint at = (slot + step) & table_mask;
                uint4 entry = g_table.Load4(at * 16);
                if ((entry.x | entry.y) == 0) {
                    break;
                }
                if (entry.x == c_lo && entry.y == c_hi) {
                    // Named by an instance (built, waiting or evicted): the
                    // LRU's mark, read back once the list has run. Skipped on
                    // a non-sampled frame (`stamp == 0`, ReTerry v0.9.0
                    // `6161d06`), where u2 is a dummy never written.
                    if (stamp != 0) {
                        g_used.Store(at * 4, stamp);
                    }
                    h_lo = entry.z;
                    h_hi = entry.w;
                    // Host address 0: its build waits for a later frame
                    // (the per-frame budget): masked meanwhile.
                    found = (h_lo | h_hi) != 0;
                    not_ready = !found;
                    break;
                }
            }
        }

        if (found) {
            d3.z = h_lo;
            d3.w = h_hi;
        } else {
            // Mask off InstanceMask (high 8 bits of dword 12 = d3.x) and clear VA.
            d3.x &= 0x00FFFFFFu;
            d3.z = 0;
            d3.w = 0;
            if (not_ready) {
                uint seen;
                g_stats.InterlockedAdd(16, 1, seen);
            } else if (record_stats != 0u && (c_lo | c_hi) != 0) {
                uint prev;
                g_stats.InterlockedAdd(4, 1, prev);
                if (prev == 0) {
                    g_stats.Store2(8, uint2(c_lo, c_hi));
                }
            }
        }

        g_dst.Store4(dst_off + 0, d0);
        g_dst.Store4(dst_off + 16, d1);
        g_dst.Store4(dst_off + 32, d2);
        g_dst.Store4(dst_off + 48, d3);
    }

    if (record_stats != 0u) {
        // One atomic per wave rather than one per instance (SM6).
        uint wave_matched = WaveActiveCountBits(found);
        if (WaveIsFirstLane() && wave_matched != 0u) {
            uint dummy;
            g_stats.InterlockedAdd(0, wave_matched, dummy);
        }
    }
}

// A frame without a sample (`stamp == 0`; with
// `LVINUX_HW_RT_FEEDBACK_STRIDE=1`, three of four): the same remapped
// descriptors as `remap`, with no `g_used` mark and no `g_stats` atomics at
// all, so the entry binds neither and the frame's masked-instance counts stay
// as their last sampled value. ReTerry `cc56c98` (v0.9.0 `hwrt.rs:2542`),
// whose version also avoided LDS and a barrier that this `remap` no longer has.
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void remap_fast(uint3 tid : SV_DispatchThreadID) {
    uint idx = tid.x;
    if (idx >= num_instances) {
        return;
    }
    uint src_off = src_bias + idx * 64;
    uint dst_off = idx * 64;

    uint4 d0 = g_src.Load4(src_off + 0);
    uint4 d1 = g_src.Load4(src_off + 16);
    uint4 d2 = g_src.Load4(src_off + 32);
    uint4 d3 = g_src.Load4(src_off + 48);

    uint c_lo = d3.z;
    uint c_hi = d3.w;
    uint h_lo = 0;
    uint h_hi = 0;
    bool found = false;

    if ((c_lo | c_hi) != 0) {
        uint slot = hash_u64(c_lo, c_hi) & table_mask;
        [loop]
        for (uint step = 0; step < 64; ++step) {
            uint at = (slot + step) & table_mask;
            uint4 entry = g_table.Load4(at * 16);
            if ((entry.x | entry.y) == 0) {
                break;
            }
            if (entry.x == c_lo && entry.y == c_hi) {
                h_lo = entry.z;
                h_hi = entry.w;
                found = (h_lo | h_hi) != 0;
                break;
            }
        }
    }

    if (found) {
        d3.z = h_lo;
        d3.w = h_hi;
    } else {
        d3.x &= 0x00FFFFFFu;
        d3.z = 0;
        d3.w = 0;
    }

    g_dst.Store4(dst_off + 0, d0);
    g_dst.Store4(dst_off + 16, d1);
    g_dst.Store4(dst_off + 32, d2);
    g_dst.Store4(dst_off + 48, d3);
}
"#;

/// Whether this build's remap uses [`REMAP_HLSL`]'s `remap_fast`: a frame
/// that records no `g_used` mark (`stamp == 0`; with
/// `LVINUX_HW_RT_FEEDBACK_STRIDE=1` three frames of four:
/// [`FEEDBACK_FRAME_STRIDE`]) samples neither the marks nor the counts, so
/// the entry that writes neither is bound. Unset, no frame takes this path.
const fn fast_remap(stamp: u32) -> bool {
    stamp == 0
}

#[inline]
fn hash_u64(va: u64) -> u32 {
    let lo = va as u32;
    let hi = (va >> 32) as u32;
    let mut h = lo ^ hi.wrapping_mul(0x9e37_79b9);
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h
}

// ---------------------------------------------------------------------------
// Host DXR Acceleration Structure Manager
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AsKind {
    Blas,
    Tlas,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum GeomKey {
    Triangles {
        flags: i32,
        has_transform: bool,
        index_format: i32,
        vertex_format: i32,
        index_count: u32,
        vertex_count: u32,
        /// The topology ([`refit_topology`]): the title's index buffer,
        /// with a decoded meshlet buffer's content stamp XORed in, so a
        /// buffer the title wrote anew at the same address is another
        /// topology. It must be the same under a DXR 1.1 `PERFORM_UPDATE`
        /// refit; the host's copy moves at every build (`clamp_ib`).
        index_buffer: u64,
        /// The title's index buffer without the stamp: with `index_buffer`,
        /// tells a buffer rewritten at the same address from another
        /// address's buffer ([`topology_only_changed`]).
        index_va: u64,
    },
    Aabbs {
        flags: i32,
        count: u64,
    },
}

impl GeomKey {
    /// The key with its topology ([`refit_topology`]) blanked: everything a
    /// refit must find equal besides the index-buffer content. The title
    /// address stays, so another address's buffer is another geometry.
    fn without_topology(&self) -> GeomKey {
        match self {
            GeomKey::Triangles {
                flags,
                has_transform,
                index_format,
                vertex_format,
                index_count,
                vertex_count,
                index_va,
                ..
            } => GeomKey::Triangles {
                flags: *flags,
                has_transform: *has_transform,
                index_format: *index_format,
                vertex_format: *vertex_format,
                index_count: *index_count,
                vertex_count: *vertex_count,
                index_buffer: 0,
                index_va: *index_va,
            },
            GeomKey::Aabbs { .. } => self.clone(),
        }
    }
}

/// Whether a refused refit differed only in a triangle's index-buffer
/// content at the same title address ([`refit_topology`], [`GeomKey`]):
/// the title rewrote the buffer the source was built from, so a refit would
/// have read the old triangles. Not a different geometry.
fn topology_only_changed(old: &[GeomKey], new: &[GeomKey]) -> bool {
    old.len() == new.len()
        && old.iter().zip(new).any(|(old, new)| {
            old.without_topology() == new.without_topology()
                && matches!(
                    (old, new),
                    (
                        GeomKey::Triangles { index_buffer: old, .. },
                        GeomKey::Triangles { index_buffer: new, .. }
                    ) if old != new
                )
        })
}

/// Counts ([`SANITY`] 9) a [`topology_only_changed`] refusal: a
/// `PERFORM_UPDATE` refit turned into a full build because the title's
/// index buffer at the same address holds other bytes.
fn note_refit_topology_refusal(old: &[GeomKey], new: &[GeomKey]) {
    if topology_only_changed(old, new) {
        SANITY[9].fetch_add(1, Ordering::Relaxed);
    }
}

/// `topology`: the title's index buffer of each geometry, and a decoded
/// meshlet buffer's content stamp ([`refit_topology`], [`GeomKey`]).
/// `index_vas`: the same index buffers without the stamp
/// ([`GeomKey::Triangles::index_va`]).
fn geom_keys_from_descs(
    geoms: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    topology: &[u64],
    index_vas: &[u64],
) -> Vec<GeomKey> {
    geoms
        .iter()
        .zip(topology)
        .zip(index_vas)
        .map(|((g, &index_buffer), &index_va)| {
            if g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                // SAFETY: `Type == TRIANGLES`.
                let tri = unsafe { &g.Anonymous.Triangles };
                GeomKey::Triangles {
                    flags: g.Flags.0,
                    has_transform: tri.Transform3x4 != 0,
                    index_format: tri.IndexFormat.0,
                    vertex_format: tri.VertexFormat.0,
                    index_count: tri.IndexCount,
                    vertex_count: tri.VertexCount,
                    index_buffer,
                    index_va,
                }
            } else {
                // SAFETY: `Type == PROCEDURAL_PRIMITIVE_AABBS`.
                let aabb = unsafe { &g.Anonymous.AABBs };
                GeomKey::Aabbs {
                    flags: g.Flags.0,
                    count: aabb.AABBCount,
                }
            }
        })
        .collect()
}

/// A triangles geometry as its build is given it ([`HwRtManager::prepare_triangles`]).
struct PreparedTriangles {
    desc: D3D12_RAYTRACING_GEOMETRY_DESC,
    staged: u8,
    /// The stamp of the meshlet bytes decoded (0 without [`meshlet_check`]):
    /// XORed into the title's index buffer address in a refit's topology
    /// ([`refit_topology`]).
    content: u64,
    /// Set when the content stamp arrives with the list's submission (a
    /// [`LateFill`]): the caller patches the topology once the fill has run
    /// ([`late_topology`]), and a fill that gives no stamp forces a build.
    late_stamp: Option<Arc<AtomicU64>>,
    /// Whether this geometry's topology is known well enough for a refit of
    /// its source to read it: false forces a build.
    refit_safe: bool,
}

struct PreparedBlas<'a> {
    dest_va: u64,
    source_va: u64,
    was_update_req: bool,
    flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS,
    /// The title's flags before [`pc_build_flags_at`]: `LVINUX_RT_FAST_TRACE`
    /// counts and reports the builds by what the title asked
    /// ([`rt_built`]).
    title_flags: u32,
    geoms: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    /// The title's index buffer of each geometry, and a meshlet decode's
    /// content ([`refit_topology`], [`GeomKey`]).
    topology: Vec<u64>,
    /// The title's index buffer of each geometry without the content stamp
    /// ([`GeomKey::Triangles::index_va`]).
    index_vas: Vec<u64>,
    /// Late meshlet fills' stamps, by geometry and title address: patched
    /// into `topology` once the fills have run.
    late_stamps: Vec<(usize, u64, Arc<AtomicU64>)>,
    /// Every geometry's topology is known ([`PreparedTriangles::refit_safe`]):
    /// a build, not a refit, otherwise.
    refit_safe: bool,
    patches: Vec<(usize, u8)>,
    postbuild: &'a [(u64, u32)],
    /// What this build read, if every input is accounted for: recorded once
    /// the build is issued ([`skip_unchanged_blas`]).
    key: Option<BlasKey>,
    /// A rehydrate's material to keep once its build is submitted
    /// (`LVINUX_HW_RT_REHYDRATE_FULL`): only when every geometry was given.
    /// Carried into the wave ([`ReadyBlas::rehydrate`]), so a build that
    /// never reaches a recorded wave keeps nothing.
    rehydrate: Option<RehydrateKeyed>,
}

struct ReadyBlas<'a> {
    dest_va: u64,
    was_update_req: bool,
    is_refit: bool,
    flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS,
    /// [`PreparedBlas::title_flags`].
    title_flags: u32,
    geoms: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    dest_as: Arc<HostAs>,
    src_as: Option<Arc<HostAs>>,
    source_gpu_va: u64,
    scratch_off: u64,
    postbuild: &'a [(u64, u32)],
    /// [`PreparedBlas::rehydrate`]: kept only when this build is recorded in
    /// a wave that holds its scratch lease ([`HwRtManager::emit_blas_wave`]).
    rehydrate: Option<RehydrateKeyed>,
    /// What this build applies to the reuse key at [`Self::dest_va`] as the
    /// list is submitted ([`LruKey`], [`HwRtManager::emit_blas_wave`]).
    lru_key: LruKey,
}

impl HostAs {
    fn shown(&self) -> Shown {
        Shown { gpu_va: self.gpu_va, buffer: self.buffer.clone(), memory: self.memory.clone() }
    }
}

/// A TLAS buffer not going to the pool, on its way out. Its `Drop` runs on
/// the bury thread — past the fence and burial lag of
/// [`crate::host::retire`] — where the buffer is released, so that is where
/// the ledger counts it ([`Ledger::note_freed`]). A pooled TLAS is counted by
/// [`PooledAs`]'s drop instead, when the pool lets it go.
struct FreedAs {
    /// Held only so its drop releases it here, past the fence.
    _buffer: ID3D12Resource,
    bytes: u64,
}

impl Drop for FreedAs {
    fn drop(&mut self) {
        // (the resource in `self._buffer` is released just after this)
        LEDGER.note_freed(AsKind::Tlas, self.bytes);
    }
}

struct HostAs {
    kind: AsKind,
    buffer: ID3D12Resource,
    gpu_va: u64,
    size: u64,
    allow_update: bool,
    base_flags: i32,
    update_scratch: u64,
    geom_keys: Vec<GeomKey>,
    num_descs: u32,
    /// A TLAS: the BLASes its last build may name ([`BlasRefs`]).
    refs: Mutex<Option<Arc<BlasRefs>>>,
    /// A BLAS: its bytes in the budget's ledger ([`BlasMemory`]).
    memory: Option<Arc<BlasMemory>>,
    /// Set when the build recorded in a list has been submitted, so a refit
    /// may read a BLAS ([`refit_sources_built`]) and a copy may alias either
    /// kind ([`copy_may_alias`]). Until then the buffer holds whatever its
    /// last submitted build left (nothing, for a fresh one).
    built: Arc<AtomicBool>,
    /// The token of the last build of this structure recorded into a list
    /// ([`next_build_token`]); 0 before one is. With `build_in`, the host
    /// list that recorded it: the recording holds the same token, so a copy
    /// in that recording knows the build runs before it
    /// ([`build_in_recording`], [`copy_may_alias`]).
    build_token: AtomicU64,
    /// The host list ([`HostList`] address) of the recording named by
    /// `build_token`; 0 before any.
    build_in: AtomicUsize,
    /// Set by [`HwRtManager::execute_copy`] when this structure is aliased to
    /// a second console VA. [`may_reuse_in_place`] refuses to rebuild a TLAS
    /// whose buffer a copy names: the alias would otherwise be rebuilt under
    /// the other address's readers. A second worker's transient `Arc` does
    /// not set it, so concurrent THIN workers reuse one TLAS in place
    /// (Darner `353404b`).
    copied: AtomicBool,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HostAs {}
// SAFETY: as above.
unsafe impl Sync for HostAs {}

impl Drop for HostAs {
    fn drop(&mut self) {
        STATS[14].fetch_sub(self.size, Ordering::Relaxed);
        // Defer GPU resource release past in-flight submissions; a BLAS's
        // bytes are counted freed then too. With `LVINUX_AS_POOL=1` a TLAS's
        // buffer is staged in the pool here and offered to it by
        // [`PoolReturn`] where the retire queue would have freed it.
        match self.memory.take() {
            Some(memory) => retire((self.buffer.clone(), memory)),
            None => {
                if as_pool_asks(as_pool(), self.kind) {
                    // The BLASes its last build may name travel with the
                    // buffer ([`PooledAs`]), so the stale top level the
                    // buffer holds names only live BLAS buffers.
                    let refs = self.refs.get_mut().unwrap_or_else(|e| e.into_inner()).take();
                    let token = {
                        let mut pool = as_pool_lock();
                        pool.stage(
                            self.kind,
                            self.size,
                            PooledAs { buffer: Some(self.buffer.clone()), bytes: self.size, refs },
                        )
                    };
                    retire(PoolReturn { token });
                } else {
                    // Past the fence, on the bury thread, `FreedAs` counts it.
                    retire(FreedAs { _buffer: self.buffer.clone(), bytes: self.size })
                }
            }
        }
        if let Some(refs) = self.refs.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            retire(refs);
        }
    }
}

// ---------------------------------------------------------------------------
// The TLAS mirror (`tlas_map`) and the content skip's signature
// ---------------------------------------------------------------------------

/// What a top level's last submitted build read: its host buffer, the
/// instance count and host build flags, the BLAS table's generation
/// (`as_map_version`), and the revision of the instance-descriptor copy it
/// read, with nothing new left on the title side ([`Shadow::revision`],
/// [`Shadow::nothing_new`]). A later build that finds all of them equal may
/// leave the structure in place (`LVINUX_HW_RT_CONTENT_SKIP`). AMD-4K
/// `d663734`'s `TlasBuildSignature` (`rtas.rs:1795`): their
/// `hash_tlas_instance_bytes` is our copy revision, which is exact for every
/// write this tree tracks, so no bytes are read here.
#[derive(Clone, PartialEq, Eq, Debug)]
struct TlasSig {
    gpu_va: u64,
    count: u32,
    flags: u32,
    version: u64,
    stamps: Vec<u64>,
}

/// One host top level in [`HwRtManager::tlas_map`]: the buffer a per-draw
/// lookup returns and what its last submitted build read (`None` after a new
/// buffer or a copy, until a build submits).
struct TlasSlot {
    buffer: ID3D12Resource,
    sig: Option<TlasSig>,
}

/// The mirror's index of `console_va`.
fn mirror_find<T>(mirror: &[(u64, u64, T)], console_va: u64) -> Option<usize> {
    mirror.iter().position(|(va, ..)| *va == console_va)
}

/// Puts `payload` for `console_va` in the mirror at `gpu_va`, one entry per
/// console address: an entry there is replaced and given back, so the caller
/// retires its buffer past the fences (the mirror is what keeps a replaced
/// TLAS buffer alive between the map's replacement and the last list that
/// names it).
fn mirror_put<T>(
    mirror: &mut Vec<(u64, u64, T)>,
    console_va: u64,
    gpu_va: u64,
    payload: T,
) -> Option<T> {
    if let Some(at) = mirror_find(mirror, console_va) {
        mirror[at].1 = gpu_va;
        return Some(std::mem::replace(&mut mirror[at].2, payload));
    }
    mirror.push((console_va, gpu_va, payload));
    None
}

/// Removes `console_va`'s entry, giving its payload back (retired by the
/// caller).
fn mirror_remove<T>(mirror: &mut Vec<(u64, u64, T)>, console_va: u64) -> Option<T> {
    mirror_find(mirror, console_va).map(|at| mirror.swap_remove(at).2)
}

/// Why [`tlas_skip_decision`] does or does not leave a top level in place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TlasSkipDecision {
    Skip,
    Disabled,
    NoPriorBuild,
    ContentUnknown,
    BufferChanged,
    TableChanged,
    CountChanged,
    FlagsChanged,
    ContentChanged,
}

/// Whether a TLAS build of `count` instances with host flags `flags` may
/// leave the structure at `gpu_va` in place: only when the switch asks, the
/// last submitted build's signature names this same buffer, its instance copy
/// is still readable at a revision the signature recorded (so the bytes are
/// provably unchanged), and neither the BLAS table's generation, the count
/// nor the flags moved. AMD-4K `d663734` `tlas_skip_decision`
/// (`rtas.rs:1816-1866`), whose extra `RetirerNeedsEpoch` case this tree has
/// no retirer for.
#[allow(clippy::too_many_arguments)]
fn tlas_skip_decision(
    mode: ContentSkip,
    sig: Option<&TlasSig>,
    gpu_va: u64,
    count: u32,
    flags: u32,
    version: u64,
    stamps: Option<&[u64]>,
) -> TlasSkipDecision {
    if mode == ContentSkip::Off {
        return TlasSkipDecision::Disabled;
    }
    let Some(sig) = sig else { return TlasSkipDecision::NoPriorBuild };
    if sig.gpu_va != gpu_va {
        return TlasSkipDecision::BufferChanged;
    }
    let Some(stamps) = stamps else { return TlasSkipDecision::ContentUnknown };
    if sig.version != version {
        return TlasSkipDecision::TableChanged;
    }
    if sig.count != count {
        return TlasSkipDecision::CountChanged;
    }
    if sig.flags != flags {
        return TlasSkipDecision::FlagsChanged;
    }
    if sig.stamps != stamps {
        return TlasSkipDecision::ContentChanged;
    }
    TlasSkipDecision::Skip
}

/// Whether a decision lets this build be left out: only with the switch
/// fully on (`report` says what it would skip and builds anyway).
const fn skip_applies(mode: ContentSkip, decision: TlasSkipDecision) -> bool {
    matches!((mode, decision), (ContentSkip::On, TlasSkipDecision::Skip))
}

// ---------------------------------------------------------------------------
// Retired acceleration-structure buffer pool
// ---------------------------------------------------------------------------

/// `LVINUX_AS_POOL` (off by default): buffers of retired TLASes are kept, by
/// size, and a build that would create one takes the smallest big enough
/// first. The measure it answers: 30,849 fresh 4 MiB TLAS buffers (120.5 GiB
/// of create/delete churn) in run #5 with `LVINUX_HW_RT_TLAS_FRESH=1`, and the
/// driver's mapping tree that died on 2026-12-07 (see the module docs and
/// target/mapping-churn-plan.md §1, §4.1).
fn as_pool() -> bool {
    let on = crate::asked_for!("LVINUX_AS_POOL");
    static SAID: std::sync::Once = std::sync::Once::new();
    // Nothing is said with the switch off: the report line is today's then,
    // and the absence of this line is how a log says the pool was not armed.
    SAID.call_once(|| {
        if on {
            tracing::info!(
                "hwrt: the buffers of retired top levels are kept and built into again (LVINUX_AS_POOL)"
            )
        }
    });
    on
}

/// Whether `alloc_or_reuse_as` asks the pool for this request: only with the
/// switch on, and only for a TLAS. A BLAS's buffer is still named by
/// [`BlasRefs`] and [`Shown`] clones that outlive its [`HostAs`] — a TLAS or
/// a table in flight may read it — so handing one to a new build could write
/// a buffer still read; a TLAS buffer has no such holder (a descriptor slot's
/// old resource is retired past the same fence). The one thing a pooled TLAS
/// buffer brings along is the [`BlasRefs`] of its last build ([`PooledAs`]),
/// so the stale top level it holds names only live BLAS buffers. `on` is the
/// switch's value so the parity with the switch off is testable without the
/// process environment.
fn as_pool_asks(on: bool, kind: AsKind) -> bool {
    on && kind == AsKind::Tlas
}

/// Whether the pool may hold or give a buffer with the card's memory as
/// `video_memory` says it (budget and use, the budget already less the
/// headroom the pools are sized from: `crate::host::video_memory`): at or over
/// the budget the pool stays empty, and a pooled buffer is a mapping the
/// driver can give back. `None` (no host made, or the query failed, as on a
/// removed device): empty too.
fn as_pool_admits(video_memory: Option<[u64; 4]>) -> bool {
    match video_memory {
        Some([budget, used, ..]) => used < budget,
        None => false,
    }
}

/// The card's memory as the pool weighs it ([`as_pool_admits`]), read from the
/// host if it has been made (never makes it: this runs on the bury thread).
fn as_pool_video_memory() -> Option<[u64; 4]> {
    crate::host::host_made().and_then(|host| host.video_memory())
}

/// The bytes the pool keeps for `kind`: enough for the window between a build
/// and the retirement of the buffer it replaced, not for the run. At run #5's
/// rates such a buffer was free about a quarter second after its build (the
/// plan's §4.1 estimate: burial lag of 64 submissions, ~17 submissions a
/// frame at ~16 fps, so ~15 in flight), and 128 MiB holds the 4 MiB class many
/// times over. BLAS is not pooled ([`as_pool_asks`]); its cap bounds a later
/// pooling of it.
fn as_pool_cap(kind: AsKind) -> u64 {
    match kind {
        AsKind::Blas => 64 << 20,
        AsKind::Tlas => 128 << 20,
    }
}

/// Buffers of one size bucket the pool keeps: more of one size than this is
/// churn it need not follow (the pool's byte cap still applies).
const AS_POOL_PER_BUCKET: usize = 16;

/// [`AsPool`]'s counters and caps are indexed by kind: 0 BLAS, 1 TLAS.
fn kind_index(kind: AsKind) -> usize {
    match kind {
        AsKind::Blas => 0,
        AsKind::Tlas => 1,
    }
}

/// A pooled TLAS buffer with the BLASes its last build may name
/// ([`BlasRefs`]), held while the buffer is pooled and then by the [`HostAs`]
/// that takes it until its own build replaces them.
///
/// Why they travel with the buffer: a descriptor slot's new value can be read
/// by a submission already in flight (a host descriptor slot is rewritten in
/// place, and `descriptor::HostHeap::kept` holds a slot's resource because
/// "a slot the title has not rewritten since it released the resource may
/// still be read"). A fresh committed buffer was zero-filled, so such a
/// reader saw an empty structure; a reused one still holds a top level of
/// another address, whose instance data names host BLAS VAs. The [`BlasRefs`]
/// of that build hold every BLAS buffer the table named, so the stale
/// structure can only name live buffers: the reader gets wrong traces, never
/// a page fault on a freed BLAS. They are retired with the next build's
/// table, as a TLAS's refs are today, and dropped with the pool entry
/// otherwise (later than the fence that freed them, which is safe).
struct PooledAs {
    /// `Some` while the pool (or the retire queue before it) holds the
    /// buffer; taken when a build reuses it, so the drop that follows a take
    /// does not count a reuse as a free. `None` only during that take.
    buffer: Option<ID3D12Resource>,
    /// The buffer's size, for the ledger when the pool lets it go.
    bytes: u64,
    refs: Option<Arc<BlasRefs>>,
}

impl PooledAs {
    /// The buffer and refs for a new build: the buffer was never freed, so
    /// taking it out leaves nothing for the drop to count.
    fn take_parts(mut self) -> (Option<ID3D12Resource>, Option<Arc<BlasRefs>>) {
        (self.buffer.take(), self.refs.take())
    }
}

impl Drop for PooledAs {
    fn drop(&mut self) {
        // A buffer still held here is being released: the bury thread let the
        // pool offer it and the card had no room (`PoolReturn`), or the pool
        // drained or trimmed it. Past the fence, so the ledger counts it.
        if self.buffer.is_some() {
            LEDGER.note_freed(AsKind::Tlas, self.bytes);
        }
    }
}

/// A buffer the pool holds: its kind, its size in bytes (the buffer's real
/// capacity, which a build may use whole in place), and the resource.
struct PoolEntry<T> {
    kind: AsKind,
    size: u64,
    value: T,
}

/// The pool's bookkeeping and buffers. A buffer is visible to [`Self::take`]
/// only from [`Self::release`] on, which the retire object's `Drop` calls
/// after the fence and burial lag ([`crate::host::retire`]) — the moment the
/// buffer would have been freed without the pool. Apart from the resources
/// themselves the logic is plain, so it is tested with synthetic ids.
struct AsPool<T> {
    /// The token [`Self::stage`] gives the next buffer.
    next: u64,
    /// Buffers whose [`HostAs`] has been dropped and that are still in the
    /// retire queue: never taken.
    staged: Vec<(u64, PoolEntry<T>)>,
    /// Buffers the retire queue has let go of, oldest first: taken.
    ready: Vec<PoolEntry<T>>,
    /// Buffers a build took, by kind.
    taken: [u64; 2],
    /// Buffers that entered the pool when the queue released them, by kind.
    kept: [u64; 2],
    /// Buffers let go instead — over a cap, drained under pressure, or
    /// released with the card over its budget — by kind, and their bytes.
    let_go: [u64; 2],
    let_go_bytes: [u64; 2],
}

impl<T> AsPool<T> {
    const fn new() -> Self {
        AsPool {
            next: 0,
            staged: Vec::new(),
            ready: Vec::new(),
            taken: [0; 2],
            kept: [0; 2],
            let_go: [0; 2],
            let_go_bytes: [0; 2],
        }
    }

    /// Holds a buffer whose [`HostAs`] has just been dropped: [`Self::take`]
    /// cannot see it until [`Self::release`], which the retire queue runs
    /// past its fence and burial lag.
    fn stage(&mut self, kind: AsKind, size: u64, value: T) -> u64 {
        let token = self.next;
        self.next += 1;
        self.staged.push((token, PoolEntry { kind, size, value }));
        token
    }

    /// The retire queue has run for `token`'s buffer: offered to the pool if
    /// `keep` (the card has room), else let go here, where it would have been
    /// freed without the pool.
    fn release(&mut self, token: u64, keep: bool) {
        let Some(at) = self.staged.iter().position(|(t, _)| *t == token) else { return };
        let (_, entry) = self.staged.swap_remove(at);
        let kind = entry.kind;
        let i = kind_index(kind);
        if !keep || entry.size > as_pool_cap(kind) {
            self.let_go[i] += 1;
            self.let_go_bytes[i] = self.let_go_bytes[i].saturating_add(entry.size);
            return;
        }
        self.kept[i] += 1;
        self.ready.push(entry);
        self.trim(kind);
    }

    /// The smallest buffer of `kind` at least `need` bytes, with its size.
    fn take(&mut self, kind: AsKind, need: u64) -> Option<(u64, T)> {
        let mut best: Option<usize> = None;
        for (at, entry) in self.ready.iter().enumerate() {
            if entry.kind != kind || entry.size < need {
                continue;
            }
            if best.is_none_or(|best| entry.size < self.ready[best].size) {
                best = Some(at);
            }
        }
        let entry = self.ready.remove(best?);
        self.taken[kind_index(kind)] += 1;
        Some((entry.size, entry.value))
    }

    /// Lets every ready buffer go: the card is over its budget, and what the
    /// pool holds is a mapping the driver can give to the title instead.
    fn drain(&mut self) {
        for entry in self.ready.drain(..) {
            let i = kind_index(entry.kind);
            self.let_go[i] += 1;
            self.let_go_bytes[i] = self.let_go_bytes[i].saturating_add(entry.size);
        }
    }

    fn ready_len(&self, kind: AsKind) -> usize {
        self.ready.iter().filter(|entry| entry.kind == kind).count()
    }

    fn ready_bytes(&self, kind: AsKind) -> u64 {
        self.ready.iter().filter(|entry| entry.kind == kind).map(|entry| entry.size).sum()
    }

    /// Drops the oldest ready buffer of `kind` until its bytes fit
    /// [`as_pool_cap`] and no one size holds more than
    /// [`AS_POOL_PER_BUCKET`].
    fn trim(&mut self, kind: AsKind) {
        let i = kind_index(kind);
        while self.ready_bytes(kind) > as_pool_cap(kind) {
            let Some(at) = self.ready.iter().position(|entry| entry.kind == kind) else { break };
            let entry = self.ready.remove(at);
            self.let_go[i] += 1;
            self.let_go_bytes[i] = self.let_go_bytes[i].saturating_add(entry.size);
        }
        loop {
            let mut over = None;
            for (at, entry) in self.ready.iter().enumerate() {
                if entry.kind != kind {
                    continue;
                }
                let n = self
                    .ready
                    .iter()
                    .filter(|other| other.kind == kind && other.size == entry.size)
                    .count();
                if n > AS_POOL_PER_BUCKET {
                    over = Some(at);
                    break;
                }
            }
            let Some(at) = over else { break };
            // The first entry of a bucket is its oldest.
            let entry = self.ready.remove(at);
            self.let_go[i] += 1;
            self.let_go_bytes[i] = self.let_go_bytes[i].saturating_add(entry.size);
        }
    }
}

/// The pool itself. `ID3D12Resource` is free-threaded in fact but not `Send`
/// to the compiler; every touch of the pool is under this mutex.
struct AsPoolCell(Mutex<AsPool<PooledAs>>);
// SAFETY: D3D12 resources are free-threaded, and the pool is only touched
// under the mutex.
unsafe impl Sync for AsPoolCell {}

static AS_POOL: AsPoolCell = AsPoolCell(Mutex::new(AsPool::new()));

/// Buffers [`alloc_or_reuse_as`] created, by kind ([`kind_index`]): `ASMADE`
/// in the report line, and the fresh-buffer count the plan's §5.1 asks for
/// (the BLAS build counter today is an upper bound: it cannot tell a new
/// buffer from an in-place rebuild). Only moved with the switch on.
static AS_POOL_MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The pool, locked: poisoned only by a panic while it was held, which leaves
/// it whole (nothing in it points at another lock).
fn as_pool_lock() -> std::sync::MutexGuard<'static, AsPool<PooledAs>> {
    AS_POOL.0.lock().unwrap_or_else(|e| e.into_inner())
}

/// What [`HostAs::drop`] retires for a pooled buffer: the pool staged it at
/// the drop, and its `Drop` here — past the fence and burial lag of
/// [`crate::host::retire`] — is where the buffer would have been freed
/// without the pool. It is offered to the pool then, or let go if the card
/// has no room at that moment.
struct PoolReturn {
    token: u64,
}

impl Drop for PoolReturn {
    fn drop(&mut self) {
        let keep = as_pool_admits(as_pool_video_memory());
        as_pool_lock().release(self.token, keep);
    }
}

/// [`AsPool::take`] for [`alloc_or_reuse_as`], if the card has room: with it
/// at or over its budget the pool is drained first, so what it holds is not
/// VRAM held against the title. The buffer and its refs come out of the pool
/// entry here, so the entry's drop does not count a reuse as a free.
fn as_pool_take(kind: AsKind, need: u64) -> Option<(u64, ID3D12Resource, Option<Arc<BlasRefs>>)> {
    let admits = as_pool_admits(as_pool_video_memory());
    let mut pool = as_pool_lock();
    if !admits {
        pool.drain();
        return None;
    }
    let (size, pooled) = pool.take(kind, need)?;
    let (buffer, refs) = pooled.take_parts();
    // (the pool never holds an entry without its buffer; if one ever were
    // empty, make a fresh buffer instead of skipping the build)
    buffer.map(|buffer| (size, buffer, refs))
}

/// The pool's part of the `hardware RT inputs` report line: buffers made and
/// reused by kind (`ASMADE`/`ASREUSED`), what the pool kept and let go, and
/// what it holds now. Empty with the switch off, so that line is today's.
fn as_pool_line() -> String {
    if !as_pool() {
        return String::new();
    }
    let admits = as_pool_admits(as_pool_video_memory());
    let mut pool = as_pool_lock();
    if !admits {
        // The card went over its budget since the last line: nothing stays.
        pool.drain();
    }
    as_pool_text(&pool)
}

fn as_pool_text(pool: &AsPool<PooledAs>) -> String {
    let [blas, tlas] = [AsKind::Blas, AsKind::Tlas].map(kind_index);
    let made = |i: usize| AS_POOL_MADE[i].load(Ordering::Relaxed);
    let mb = |b: u64| b >> 20;
    format!(
        "; AS pool: buffers made TLAS {} BLAS {}, reused TLAS {} BLAS {}; kept past their fence TLAS {} BLAS {}; \
         let go TLAS {} BLAS {} ({} MB; over a cap, or the card over its budget); holding TLAS {} ({} MB) BLAS {} \
         ({} MB), {} in the retire queue",
        made(tlas),
        made(blas),
        pool.taken[tlas],
        pool.taken[blas],
        pool.kept[tlas],
        pool.kept[blas],
        pool.let_go[tlas],
        pool.let_go[blas],
        mb(pool.let_go_bytes[tlas] + pool.let_go_bytes[blas]),
        pool.ready_len(AsKind::Tlas),
        mb(pool.ready_bytes(AsKind::Tlas)),
        pool.ready_len(AsKind::Blas),
        mb(pool.ready_bytes(AsKind::Blas)),
        pool.staged.len(),
    )
}

struct ScratchPool {
    postbuild: ID3D12Resource,
    stats: ID3D12Resource,
    stats_rb: Option<(ID3D12Resource, *const u32)>,
}

// SAFETY: D3D12 resources and persistently mapped readback pointer are
// free-threaded; accessed under `Mutex`.
unsafe impl Send for ScratchPool {}

/// CPU-cached linear-probing BLAS remap hash table (`console_va -> host_va`),
/// one per shape: with the waiting/evicted dummies a sampled frame needs, and
/// without them (the other frames with `LVINUX_HW_RT_FEEDBACK_STRIDE=1`;
/// unset, only the full shape is ever filled). Rebuilt in cached RAM only
/// when `as_map_version` changes, then copied sequentially (write-only) into
/// each TLAS upload buffer with zero WC reads.
#[derive(Default)]
struct CachedBlasTable {
    version: u64,
    cap: u32,
    entries: Vec<[u64; 2]>,
    /// The buffers of the BLASes in `entries`.
    refs: Option<Arc<BlasRefs>>,
}

struct DecodedIb {
    buffer: ID3D12Resource,
    gpu_va: u64,
    icount: u32,
    /// The title memory decoded ([`decode_title_meshlet_ib`]), its first 16
    /// bytes (checked every frame), and its full stamp (0 without
    /// [`meshlet_check`]).
    source: u64,
    head16: [u8; 16],
    stamp: u64,
    /// The frame title memory's header was last checked.
    checked_at: AtomicU64,
    /// The frame title memory's full stamp was last checked.
    full_checked_at: AtomicU64,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for DecodedIb {}
// SAFETY: as above.
unsafe impl Sync for DecodedIb {}

impl Drop for DecodedIb {
    fn drop(&mut self) {
        retire_resource(self.buffer.clone());
    }
}

/// A bottom structure as the instances of a top level may name it ([`HwRtManager::shown`]).
#[derive(Clone)]
struct Shown {
    gpu_va: u64,
    buffer: ID3D12Resource,
    memory: Option<Arc<BlasMemory>>,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Shown {}
// SAFETY: as above.
unsafe impl Sync for Shown {}

struct HwRtManager {
    device: ID3D12Device,
    device5: ID3D12Device5,
    remap_root: ID3D12RootSignature,
    remap_pso: ID3D12PipelineState,
    /// `REMAP_HLSL`'s `remap_fast`: the same remap with no `g_used` mark and
    /// no `g_stats` atomics, for a build whose frame does not sample them
    /// ([`fast_remap`]).
    remap_fast_pso: ID3D12PipelineState,
    /// `SANITIZE_HLSL`: its root signature, `clamp_ib`, `copy_vb`.
    sanitize_root: ID3D12RootSignature,
    clamp_ib_pso: ID3D12PipelineState,
    copy_vb_pso: ID3D12PipelineState,
    /// Three NaN vertices (at 0) and a NaN box (at 64): what a geometry that
    /// cannot be given is built from, inactive, in its place.
    inactive: ID3D12Resource,
    leases: Mutex<LeasePool<ID3D12Resource>>,
    empty_tlas: Arc<HostAs>,
    as_map: RwLock<HashMap<u64, Arc<HostAs>>>,
    /// Per console address, the live top level a per-draw lookup returns: its
    /// host GPU VA, its buffer (kept alive here, so a buffer `as_map` has
    /// replaced is retired past the fences rather than dropped under a reader)
    /// and its last build's signature ([`TlasSig`]). [`tlas_gpu_va`] is called
    /// for every draw, and `as_map` is written by every BLAS build for
    /// thousands of entries; this is 1-4. ReTerry `cc56c98` (v0.9.0
    /// `hwrt.rs:2820`). Lock order: after `as_map`, never held across a list's
    /// locks.
    tlas_map: RwLock<Vec<(u64, u64, TlasSlot)>>,
    /// Monotonically incremented whenever a BLAS `console_va -> host_va`
    /// mapping is inserted, replaced with a new GPU VA, copied, or evicted.
    as_map_version: AtomicU64,
    /// Indexed by `want_feedback`: 1 is the shape a sampled frame uploads
    /// (with waiting/evicted dummies), 0 the ready-only shape of the frames
    /// without a sample (`LVINUX_HW_RT_FEEDBACK_STRIDE=1`: three of four).
    blas_table: Mutex<[CachedBlasTable; 2]>,
    /// Per console address, the bottom structure whose build or copy lies in lists submitted so
    /// far: what a top level's instances are given. `as_map` is written as lists are recorded,
    /// up to a frame ahead of the submitting thread, and a top level's table is filled as its
    /// list is submitted: filled from `as_map` it named structures the card had not built yet,
    /// whose memory rays then walked (a lost card with no list of ours stopped; RTX 4080, 30 Nov 2026).
    /// Lock order: after `as_map`.
    shown: RwLock<HashMap<u64, Shown>>,
    /// Cache of decoded title meshlet index buffers (`(ib_va, icount, vcount, flip)` -> UPLOAD buffer).
    /// Skinned dynamic BLAS updates reuse the same immutable meshlet IB every frame.
    decoded_ibs: RwLock<HashMap<(u64, u32, u32, bool), Arc<DecodedIb>>>,
    /// Cache of scanned `max_idx` for standard (non-meshlet) index buffers so
    /// per-frame dynamic BLAS updates skip `VirtualQuery` + linear CPU scans.
    /// Only a hint for widening `VertexCount`: every build's indices are
    /// clamped on the card against the count given (`clamp_ib`).
    validated_ibs: RwLock<HashMap<(u64, u32, i32), u32>>,
    pool: Mutex<ScratchPool>,
    /// BLAS requests past the frame's budget (#3706). Lock order:
    /// `blas_table`, this, `as_map`.
    queue: Mutex<BlasQueue>,
    /// The BLAS budget's LRU (#3706). Lock order: `blas_table`, `queue`,
    /// this, `as_map`.
    lru: Mutex<BlasLru>,
    /// Readback buffers for the TLASes' marks ([`Feedback`]).
    readbacks: Mutex<LeasePool<ID3D12Resource>>,
    /// The BLAS budget in bytes and the frame it was looked at.
    blas_budget: Mutex<(u64, u64)>,
}

// SAFETY: D3D12 devices, roots, PSOs and synchronized maps are free-threaded.
unsafe impl Send for HwRtManager {}
// SAFETY: as above.
unsafe impl Sync for HwRtManager {}

static STATS: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];
// 0: blas_builds, 1: blas_refits, 2: tlas_builds, 3: rehydrates, 4: copies,
// 5: structures freed with title memory (the LRU's evictions are `LRU[0]`),
// 6: tlas_hits, 7: tlas_misses, 8: decoded_quant24_vbs,
// 9: decoded_meshlet_ibs, 10: blas_update_fallbacks, 11: blas_waves,
// 12: blas_prep_us, 13: tlas_prep_us,
// (ours) 14: bytes of host structures alive, 15: bytes decoded (quant24
// vertices, meshlet indices), 16: builds/refits skipped unchanged
// (`LVINUX_SKIP_UNCHANGED_BLAS=1`), 17: decoded meshlet IB cache entries
// dropped with the title memory that gave them (`title_memory_freed_many`)

/// What the builds were given since the start (#3706): 0 index buffers
/// clamped on the card, 1 vertex buffers sanitised on the card, 2 geometries
/// given inactive in their place, 3 geometries whose `VertexCount` stays
/// below an index the CPU saw (those triangles degenerate), 4 pieces of
/// scratch/instance/copy memory made, 5 their bytes, 6 index buffers widened
/// by the translation-time hint (an index past the count the title gave,
/// covered by the same shadow buffer: `eff_vc` rose to it), 7 geometries
/// given inactive because their transform could not be read
/// ([`tx_missing_out`]), 8 cached meshlet decodes refused revalidation and
/// decoded again ([`meshlet_entry_counted`]), 9 `PERFORM_UPDATE` refits
/// refused for changed topology and built instead
/// ([`note_refit_topology_refusal`]).
static SANITY: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The decoded-geometry extrema since the last report line ([`note_decoded`],
/// read by `report_line`): the widest per-axis AABB extent and the largest
/// |component|, each with the console vertex buffer that gave it.
#[derive(Clone, Copy, Default)]
struct DecodedExtrema {
    extent: f32,
    extent_axes: [f32; 3],
    extent_vb: u64,
    max_abs: f32,
    max_abs_vb: u64,
}

static DECODED: Mutex<DecodedExtrema> = Mutex::new(DecodedExtrema {
    extent: 0.0,
    extent_axes: [0.0; 3],
    extent_vb: 0,
    max_abs: 0.0,
    max_abs_vb: 0,
});

/// The three widest decoded-geometry extents since the start, largest first:
/// `(widest per-axis extent, the per-axis extents, console vertex buffer)`.
/// Kept across report lines (the per-line pair above resets) so a burst
/// between lines is not lost.
static DECODED_TOP: Mutex<[(f32, [f32; 3], u64); 3]> = Mutex::new([(0.0, [0.0; 3], 0); 3]);

/// Notes one decoded geometry for the next report line: its widest extent and
/// largest |component|, each with the console vertex buffer that gave it, and
/// the three widest extents since the start.
fn note_decoded(vertex_buffer: u64, e: Extrema) {
    let axes = e.extent();
    let widest = axes.iter().copied().fold(0.0f32, f32::max);
    {
        let mut d = DECODED.lock().unwrap_or_else(|p| p.into_inner());
        if widest >= d.extent {
            d.extent = widest;
            d.extent_axes = axes;
            d.extent_vb = vertex_buffer;
        }
        if e.max_abs >= d.max_abs {
            d.max_abs = e.max_abs;
            d.max_abs_vb = vertex_buffer;
        }
    }
    if widest > 0.0 {
        let mut top = DECODED_TOP.lock().unwrap_or_else(|p| p.into_inner());
        if widest > top[2].0 {
            top[2] = (widest, axes, vertex_buffer);
            top.sort_by(|a, b| b.0.total_cmp(&a.0));
        }
    }
}

/// Compute programs with traversal loops, as their translations come (from
/// the translator or the shader cache): all lifted, some, none.
static PROGRAMS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Their dispatches since the last report line: all lifted, some, none.
static DISPATCHES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// 0: every loop lifted, 1: some, 2: none; `None` without loops.
fn lift_class(q: &lvinux_shader::emit::RayQueries) -> Option<usize> {
    let (found, lifted) = (q.found(), q.lifted());
    (found > 0).then_some(if lifted == found { 0 } else if lifted > 0 { 1 } else { 2 })
}

/// A compute program's translation is there (`crate::pipeline`): one line
/// for one with traversal loops, how many of them run on the card's ray
/// tracing hardware and why the first that does not.
pub(crate) fn note_program(container: &[u8], q: &lvinux_shader::emit::RayQueries) {
    if !requested() {
        return;
    }
    let Some(class) = lift_class(q) else { return };
    PROGRAMS[class].fetch_add(1, Ordering::Relaxed);
    tracing::info!(
        program = format_args!("{:08x}", lvinux_shader::emit::program_key(container)),
        "ray queries lifted {} of {} (bvh64 {}/{}, bvh32 {}/{}), fell back: {}",
        q.lifted(),
        q.found(),
        q.lifted[0],
        q.found[0],
        q.lifted[1],
        q.found[1],
        q.why.as_deref().unwrap_or("none")
    );
}

/// A dispatch of a compute program ([`note_program`]).
pub(crate) fn note_dispatch(q: &lvinux_shader::emit::RayQueries) {
    if let Some(class) = lift_class(q) {
        DISPATCHES[class].fetch_add(1, Ordering::Relaxed);
    }
}

/// `LVINUX_HW_RT_EDGE` (on unless `0`): `report_line`'s decoded-geometry
/// extrema ([`Extrema`]), for the giant triangle slivers seen in play with
/// hardware RT. The per-vertex tracking itself is unconditional — a compare
/// or two a vertex on a CPU pass that already reads every vertex — so the
/// switch only leaves the line out.
fn edge_report() -> bool {
    crate::toggled!("LVINUX_HW_RT_EDGE")
}

/// The counters the `hardware RT` report line prints, loaded together when
/// the line is due, so its text is a pure function of them ([`report_text`]).
struct ReportCounts {
    blas: u64,
    tlas: u64,
    built: u64,
    refit: u64,
    rebuilt: u64,
    rehydrated: u64,
    builds: u64,
    tlas_found: u64,
    tlas_missed: u64,
    copies: u64,
    copy_refused: u64,
    copy_unseen: u64,
    freed: u64,
    quant24_vbs: u64,
    meshlet_ibs: u64,
    decoded_mb: u64,
    cache_dropped: u64,
    blas_prep_ms: u64,
    tlas_prep_ms: u64,
    skipped_unchanged: u64,
    as_memory_mb: u64,
}

/// The `hardware RT` report line, as text: [`ReportCounts`] with the copy
/// gating counters ([`COPY_REFUSED`], [`COPY_UNSEEN`]) in their slots. Pure,
/// so the wording and counter order are testable without a device.
fn report_text(c: &ReportCounts) -> String {
    format!(
        "hardware RT: BLAS live {} (built {}, refit {}, refit->rebuild {}, rehydrated {}), TLAS live {} \
         (builds {}), TLAS asked {} found / {} misses (console TLAS with no host one), copies {} ({} refused \
         unbuilt, {} source unseen), freed with title memory {}, \
         quant24 VB {} / meshlet IB {} decoded ({} MB), meshlet IB cache dropped {}, BLAS prep {} ms, TLAS prep \
         {} ms, skipped unchanged {}, AS memory {} MB",
        c.blas,
        c.built,
        c.refit,
        c.rebuilt,
        c.rehydrated,
        c.tlas,
        c.builds,
        c.tlas_found,
        c.tlas_missed,
        c.copies,
        c.copy_refused,
        c.copy_unseen,
        c.freed,
        c.quant24_vbs,
        c.meshlet_ibs,
        c.decoded_mb,
        c.cache_dropped,
        c.blas_prep_ms,
        c.tlas_prep_ms,
        c.skipped_unchanged,
        c.as_memory_mb,
    )
}

/// The lines of the log every five seconds, over `frames` frames.
pub(crate) fn report_line(frames: f64) {
    if !requested() {
        return;
    }
    let [whole, partly, none] = PROGRAMS.each_ref().map(|c| c.load(Ordering::Relaxed));
    let [dw, dp, dn] = DISPATCHES.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames.max(1.0));
    tracing::info!(
        "ray queries: lifted shaders {whole}, partly {partly}, fell back {none} (software); per frame \
         {dw:.1} dispatches all lifted, {dp:.1} partly, {dn:.1} none"
    );
    let Some(mgr) = manager() else {
        tracing::info!("hardware RT: no DXR 1.1 manager (the card lacks tier 1.1, or it failed to start)");
        return;
    };
    let (blas, tlas) = {
        let map = mgr.as_map.read().unwrap_or_else(|e| e.into_inner());
        map.values().fold((0u32, 0u32), |(b, t), e| if e.kind == AsKind::Blas { (b + 1, t) } else { (b, t + 1) })
    };
    let s = |i: usize| STATS[i].load(Ordering::Relaxed);
    let counts = ReportCounts {
        blas: u64::from(blas),
        tlas: u64::from(tlas),
        built: s(0),
        refit: s(1),
        rebuilt: s(10),
        rehydrated: s(3),
        builds: s(2),
        tlas_found: s(6),
        tlas_missed: s(7),
        copies: s(4),
        copy_refused: COPY_REFUSED.load(Ordering::Relaxed),
        copy_unseen: COPY_UNSEEN.load(Ordering::Relaxed),
        freed: s(5),
        quant24_vbs: s(8),
        meshlet_ibs: s(9),
        decoded_mb: s(15) >> 20,
        cache_dropped: s(17),
        blas_prep_ms: s(12) / 1000,
        tlas_prep_ms: s(13) / 1000,
        skipped_unchanged: s(16),
        as_memory_mb: s(14) >> 20,
    };
    tracing::info!("{}", report_text(&counts));
    let z = |i: usize| SANITY[i].load(Ordering::Relaxed);
    let (spare, spare_pieces) = {
        let pool = mgr.leases.lock().unwrap_or_else(|e| e.into_inner());
        (pool.free_bytes, spare_text(&pool))
    };
    // Empty with `LVINUX_AS_POOL` off, so this line is unchanged then.
    let pool = as_pool_line();
    tracing::info!(
        "hardware RT inputs: index buffers clamped on the card {}, vertex buffers sanitised {}, geometries \
         given inactive in their place {}, with indices past their vertex count {}, index buffers widened by the \
         translation-time hint {}, transforms unreadable (geometry given inactive) {}; meshlet cache \
         trusted/same {}/{}; meshlet IB revalidations refused {}; refits refused for changed topology {}; \
         build memory pieces made {} ({} MB), spare {} MB{}; BLAS inputs read by copies {}, in place {}{}",
        z(0),
        z(1),
        z(2),
        z(3),
        z(6),
        z(7),
        MESHLET_LOOKS[0].load(Ordering::Relaxed),
        MESHLET_LOOKS[1].load(Ordering::Relaxed),
        z(8),
        z(9),
        z(4),
        z(5) >> 20,
        spare >> 20,
        spare_pieces,
        SOFT_READ_STATS[0].load(Ordering::Relaxed),
        SOFT_READ_STATS[1].load(Ordering::Relaxed),
        pool,
    );
    if demote_on() {
        let d = |i: usize| DEMOTE[i].load(Ordering::Relaxed);
        tracing::info!(
            demoted = d(0),
            input_mb = d(1) >> 20,
            not_live = d(2),
            inputs_moved = d(3),
            abandoned = d(4),
            "hardware RT demote: idle updatable structures built again without ALLOW_UPDATE \
             (LVINUX_AS_DEMOTE)"
        );
    }
    // The decoded-geometry extrema ([`Extrema`]): reset every line, printed
    // when `LVINUX_HW_RT_EDGE` allows it.
    let (since, top) = {
        let mut decoded = DECODED.lock().unwrap_or_else(|e| e.into_inner());
        let since = *decoded;
        *decoded = DecodedExtrema::default();
        (since, *DECODED_TOP.lock().unwrap_or_else(|e| e.into_inner()))
    };
    if edge_report() && since.max_abs_vb != 0 {
        let widest: Vec<String> = top
            .iter()
            .filter(|(extent, ..)| *extent > 0.0)
            .map(|(extent, _, vb)| format!("{extent:.1e} at vb {vb:#x}"))
            .collect();
        tracing::info!(
            "hardware RT decoded geometry since the last line: extent max {:.1e} (x {:.1e}, y {:.1e}, z {:.1e}) \
             at vb {:#x}; max |pos| {:.1e} at vb {:#x}; widest this run {}",
            since.extent,
            since.extent_axes[0],
            since.extent_axes[1],
            since.extent_axes[2],
            since.extent_vb,
            since.max_abs,
            since.max_abs_vb,
            if widest.is_empty() { "none".to_string() } else { widest.join("; ") },
        );
    }
    let waiting = mgr.queue.lock().unwrap_or_else(|e| e.into_inner()).waiting.len();
    // The card's count of instances masked for a BLAS not built yet, as of
    // its last copy back (every TLAS build).
    let masked_total = {
        let pool = mgr.pool.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: persistently mapped 256-byte readback buffer.
        pool.stats_rb.as_ref().map_or(0, |&(_, ptr)| u64::from(unsafe { ptr.add(4).read_volatile() }))
    };
    let masked = masked_total.saturating_sub(BUDGET[9].swap(masked_total, Ordering::Relaxed));
    let b = |i: usize| BUDGET[i].load(Ordering::Relaxed);
    let most = |i: usize| BUDGET[i].swap(0, Ordering::Relaxed);
    let skipped = BUDGET[10].swap(0, Ordering::Relaxed) as f64 / frames.max(1.0);
    let cap = frame_caps().builds;
    tracing::info!(
        "hardware RT budget (per frame {cap} builds+rehydrates / {} MB inputs, {REFITS_PER_FRAME} refits): \
         deferred builds {}, rehydrates {}, refits {}; per frame at most {} given, {} deferred; at most {} waiting, \
         {waiting} now; frames with a backlog {}; chunks {}; past the budget (postbuild/copy) {}; instances masked \
         for a BLAS not built yet {masked}; skipped unchanged {skipped:.1}/frame",
        BUILD_BYTES_PER_FRAME >> 20,
        b(0),
        b(1),
        b(2),
        most(6),
        most(7),
        most(8),
        b(3),
        b(4),
        b(5),
    );
    // The two default-off switches: their lines are absent (today's log)
    // unless one is set.
    let content = content_skip();
    if content != ContentSkip::Off {
        let [skipped_tlas, would, rejected, deferred] =
            CSKIP.each_ref().map(|c| c.load(Ordering::Relaxed));
        tracing::info!(
            "hardware RT content skip (LVINUX_HW_RT_CONTENT_SKIP={}): top-level builds skipped {skipped_tlas}, \
             would be skipped {would} (report), decisions rejected {rejected}, BLAS requests deferred by the \
             governor {deferred}; builds+rehydrates a frame {cap}",
            if content == ContentSkip::On { "1" } else { "report" },
        );
    }
    let fast = fast_trace();
    if fast != FastTrace::Off {
        let [top, top_up, bottom_refit, bottom_static, bottom_up] =
            FT_BUILDS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
        let changed = FT_CHANGED.swap(0, Ordering::Relaxed);
        tracing::info!(
            "hardware RT build flags (LVINUX_RT_FAST_TRACE={}): top-level builds {top}, updates {top_up}; \
             bottom-level builds {bottom_refit} refittable and {bottom_static} never refitted, updates \
             {bottom_up}; built with PREFER_FAST_TRACE in place of PREFER_FAST_BUILD by the switch {changed}",
            match fast {
                FastTrace::Mode1 => "1",
                FastTrace::All => "all",
                _ => "report",
            },
        );
    }
    // `LVINUX_HW_RT_REHYDRATE_FULL`: absent (today's log) unless set.
    if rehydrate_full() {
        let r = |i: usize| RH[i].load(Ordering::Relaxed);
        let unkeyed: u64 = (0..8).map(|i| r(RH_UNKEYED + i)).sum();
        let (entries, bytes) = {
            let cache = rehydrate_cache();
            cache.as_ref().map_or((0, 0), |c| c.kept())
        };
        tracing::info!(
            "hardware RT rehydrate cache (LVINUX_HW_RT_REHYDRATE_FULL=1): keyed {} ({} MB read: hashed, then \
             re-read and byte-compared), not \
             keyed {unkeyed} (late read {}, plain input {}, procedural {}, transform {}, bad shape {}, unreadable \
             {}, too big {}, postbuild {}); verified hits {} ({} MB of structures reused), same key, other bytes \
             {} (must be 0), changed or not re-readable while being built {}, no entry {}, build not sent {}; kept \
             {} ({} MB of {} \
             MB), evicted {}",
            r(RH_KEYED),
            r(RH_READ_BYTES) >> 20,
            r(RH_UNKEYED),
            r(RH_UNKEYED + 1),
            r(RH_UNKEYED + 2),
            r(RH_UNKEYED + 3),
            r(RH_UNKEYED + 4),
            r(RH_UNKEYED + 5),
            r(RH_UNKEYED + 6),
            r(RH_UNKEYED + 7),
            r(RH_HITS),
            r(RH_HIT_BYTES) >> 20,
            r(RH_MISMATCH),
            r(RH_CHANGED),
            r(RH_MISS),
            r(RH_UNSENT),
            entries,
            bytes >> 20,
            REHYDRATE_FULL_BYTES >> 20,
            r(RH_EVICTED),
        );
    }
    // The BLAS budget (#3706): live in the lookup table (each structure
    // once), pinned (out of it, still held by a TLAS or a list in flight),
    // freed only past the last fence that could see them.
    let (live_n, live_bytes) = {
        let map = mgr.as_map.read().unwrap_or_else(|e| e.into_inner());
        let mut seen = std::collections::HashSet::new();
        map.values()
            .filter(|e| e.kind == AsKind::Blas && seen.insert(Arc::as_ptr(e) as usize))
            .fold((0u64, 0u64), |(n, b), e| (n + 1, b + e.size))
    };
    let alive = LEDGER.alive.load(Ordering::Relaxed);
    let (evicted_now, kept) = {
        let lru = mgr.lru.lock().unwrap_or_else(|e| e.into_inner());
        (lru.evicted.len(), lru.recipes.len())
    };
    let l = |i: usize| LRU[i].load(Ordering::Relaxed);
    // The per-kind split (§5.2): BLAS bytes are the figure above (the ledger
    // has always held only those); TLAS buffers are counted where the retire
    // queue, or the AS pool, releases them.
    let [blas_freed, blas_freed_bytes, tlas_freed, tlas_freed_bytes] = [
        LEDGER.freed_n[0].load(Ordering::Relaxed),
        LEDGER.freed_bytes[0].load(Ordering::Relaxed),
        LEDGER.freed_n[1].load(Ordering::Relaxed),
        LEDGER.freed_bytes[1].load(Ordering::Relaxed),
    ];
    tracing::info!(
        "hardware RT BLAS memory: budget {} MB, live {} MB ({live_n} BLAS), pinned {} MB; evicted {} ({} MB), {evicted_now} evicted now, named again {}, rebuilt after eviction {}; bytes freed past their fence {} MB (of them evicted {} MB); freed past their fence by kind BLAS {} ({} MB), TLAS {} ({} MB); requests kept {kept}; TLAS marks read {}, lost {}",
        l(4) >> 20,
        live_bytes >> 20,
        alive.saturating_sub(live_bytes) >> 20,
        l(0),
        l(1) >> 20,
        l(3),
        l(2),
        LEDGER.freed.load(Ordering::Relaxed) >> 20,
        LEDGER.freed_evicted.load(Ordering::Relaxed) >> 20,
        blas_freed,
        blas_freed_bytes >> 20,
        tlas_freed,
        tlas_freed_bytes >> 20,
        l(5),
        l(6),
    );
}

// ---------------------------------------------------------------------------
// Mapping burst: committed buffers per presenter tick (`LVINUX_MAPPING_BURST`)
// ---------------------------------------------------------------------------

/// Committed buffers made by this module since the start, as (count, bytes):
/// every buffer [`create_default_buffer`] makes (the AS buffers, the lease
/// scratch, the one-off scratch) and the readback buffers
/// ([`HwRtManager::readback`]). The host's own buffer families are added from
/// `crate::host::MADE` when the line is made. For the mapping-burst line.
static BURST_MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Of [`BURST_MADE`], the AS buffers, by kind ([`kind_index`]): count, bytes.
static BURST_AS: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

/// AS buffers a build took from the pool instead of making one, by kind: no
/// mapping, which is the pool's point. Zero with the pool off.
static BURST_REUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The mapping-burst line's threshold: committed buffers made in one
/// presenter tick (~1 s). Run #5 made 30,849 TLAS buffers in 513 s = 60.1 a
/// second (`target/mapping-churn-plan.md` §1), the rate of the run family
/// that died on 2026-12-07; 64 is just above it, so a second at that churn
/// prints a line (any host buffer at all tips it over), while menus and
/// loads, an order of magnitude below, stay quiet. At most one line a
/// second — the same rate as the existing `frame times` line.
const MAPPING_BURST_LEAST: u64 = 64;

/// The counters [`burst_totals`] reads and their difference across one tick:
/// plain numbers, so the line's arithmetic is testable without a card.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct BurstTotals {
    /// [`BURST_MADE`]: every committed buffer this module made.
    made_n: u64,
    made_bytes: u64,
    /// [`BURST_AS`] by kind: count, bytes.
    as_made: [[u64; 2]; 2],
    /// [`BURST_REUSED`] by kind.
    reused: [u64; 2],
    /// `crate::host::MADE`'s own buffer families: count, bytes.
    host_n: u64,
    host_bytes: u64,
}

/// The `crate::host::MADE` (count, bytes) pairs the burst line adds: upload,
/// shared (CPU-visible) and the card's own buffers.
const HOST_MADE_PAIRS: [usize; 3] = [0, 2, 4];

fn burst_totals() -> BurstTotals {
    let mut totals = BurstTotals {
        made_n: BURST_MADE[0].load(Ordering::Relaxed),
        made_bytes: BURST_MADE[1].load(Ordering::Relaxed),
        ..Default::default()
    };
    for i in 0..2 {
        totals.as_made[i] =
            [BURST_AS[i][0].load(Ordering::Relaxed), BURST_AS[i][1].load(Ordering::Relaxed)];
        totals.reused[i] = BURST_REUSED[i].load(Ordering::Relaxed);
    }
    for pair in HOST_MADE_PAIRS {
        totals.host_n += crate::host::MADE[pair].load(Ordering::Relaxed);
        totals.host_bytes += crate::host::MADE[pair + 1].load(Ordering::Relaxed);
    }
    totals
}

/// What `now` holds over `before` (every counter rises; a wrap saturates).
fn burst_since(now: &BurstTotals, before: &BurstTotals) -> BurstTotals {
    let since = |now: u64, before: u64| now.saturating_sub(before);
    BurstTotals {
        made_n: since(now.made_n, before.made_n),
        made_bytes: since(now.made_bytes, before.made_bytes),
        as_made: std::array::from_fn(|i| {
            [since(now.as_made[i][0], before.as_made[i][0]), since(now.as_made[i][1], before.as_made[i][1])]
        }),
        reused: std::array::from_fn(|i| since(now.reused[i], before.reused[i])),
        host_n: since(now.host_n, before.host_n),
        host_bytes: since(now.host_bytes, before.host_bytes),
    }
}

/// Whether a tick's committed buffers are worth a line.
fn mapping_burst_wanted(made: u64) -> bool {
    made >= MAPPING_BURST_LEAST
}

/// Milliseconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SS.mmmZ` (UTC), so
/// the line can be read beside `journalctl -k --utc`.
fn utc_text(ms: u128) -> String {
    let secs = (ms / 1000) as i64;
    let millis = (ms % 1000) as u32;
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let (hour, minute, second) = (rest / 3600, rest % 3600 / 60, rest % 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// The line: what was made, in what window (UTC), and the AS split.
fn mapping_burst_text(
    d: &BurstTotals,
    elapsed: std::time::Duration,
    started_ms: u128,
    ended_ms: u128,
    pool: bool,
) -> String {
    let mb = |bytes: u64| bytes >> 20;
    let as_made = d.as_made[0][0] + d.as_made[1][0];
    let mut split = format!("AS TLAS {} made ({} MB)", d.as_made[1][0], mb(d.as_made[1][1]));
    if pool {
        split += &format!(", {} reused", d.reused[1]);
    }
    split += &format!("; AS BLAS {} made ({} MB)", d.as_made[0][0], mb(d.as_made[0][1]));
    if pool {
        split += &format!(", {} reused", d.reused[0]);
    }
    split += &format!(
        "; other hwrt buffers {} made ({} MB); host buffers {} made ({} MB)",
        d.made_n.saturating_sub(as_made),
        mb(d.made_bytes.saturating_sub(d.as_made[0][1] + d.as_made[1][1])),
        d.host_n,
        mb(d.host_bytes),
    );
    format!(
        "mapping burst: {} committed buffers, {} MB in the last {:.2} s, window {} to {} UTC ({split})",
        d.made_n + d.host_n,
        mb(d.made_bytes + d.host_bytes),
        elapsed.as_secs_f64(),
        utc_text(started_ms),
        utc_text(ended_ms),
    )
}

/// `LVINUX_MAPPING_BURST=1`: on the presenter's ~1 s tick, log the committed
/// buffers made since the last tick when there are at least
/// [`MAPPING_BURST_LEAST`] of them, with the window in UTC so a kernel event
/// (`journalctl -k --utc`) can be matched to the second that covered it.
/// Off: nothing but the cached switch read — no clock, no line; the counters
/// still move (one relaxed atomic per committed buffer, the same order as the
/// `MADE`/`SANITY` counters already on those paths).
pub(crate) fn mapping_burst(elapsed: std::time::Duration) {
    if !crate::asked_for!("LVINUX_MAPPING_BURST") {
        return;
    }
    // The previous tick's counters and UTC moment (present thread only).
    static LAST: Mutex<Option<(BurstTotals, std::time::SystemTime)>> = Mutex::new(None);
    let now = std::time::SystemTime::now();
    let totals = burst_totals();
    let previous = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace((totals, now));
    let Some((before, started)) = previous else {
        // The first tick has no window yet; the next one does.
        return;
    };
    let d = burst_since(&totals, &before);
    if !mapping_burst_wanted(d.made_n + d.host_n) {
        return;
    }
    let ms = |time: std::time::SystemTime| {
        time.duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis())
    };
    tracing::info!(
        target: "lvinux_gpu::mapping",
        "{}",
        mapping_burst_text(&d, elapsed, ms(started), ms(now), crate::asked_for!("LVINUX_AS_POOL"))
    );
}

fn create_default_buffer(
    device: &ID3D12Device,
    bytes: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let mut res: Option<ID3D12Resource> = None;
    let width = bytes.max(256).next_multiple_of(256);
    // SAFETY: plain committed default buffer creation.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            },
            state,
            None,
            &mut res,
        )?;
    }
    // (made: the mapping-burst line's total; the AS part is counted apart)
    BURST_MADE[0].fetch_add(1, Ordering::Relaxed);
    BURST_MADE[1].fetch_add(width, Ordering::Relaxed);
    res.ok_or_else(windows::core::Error::empty)
}

/// Names one of our structures or their scratch, so that a device-removed
/// page fault (`crate::host::log_removal_context`) says it was inside one.
/// Only with the faulting address kept ([`crate::host::dred_kept`]).
fn name(buffer: &ID3D12Resource, text: impl FnOnce() -> String) {
    if crate::host::dred_kept().0 {
        // SAFETY: a plain call on a live object.
        let _ = unsafe { buffer.SetName(&windows::core::HSTRING::from(text())) };
    }
}

/// Which barrier form a ray-tracing batch's completion takes: the enhanced
/// global barrier (`ID3D12GraphicsCommandList7::Barrier`) when the list
/// exposes the interface, the device reports enhanced-barrier support
/// (`D3D12_FEATURE_DATA_D3D12_OPTIONS12::EnhancedBarriersSupported`) and
/// [`enhanced_barriers_enabled`] allows it, the legacy `ResourceBarrier`
/// shape otherwise (ReTerry `7645e47`; their fallback is `list7.is_none()`).
/// The interface alone is not enough: barrier support is a device
/// capability, and a device that lacks it makes `Barrier` illegal even
/// though the list exposes the interface. The enhanced form names the writes
/// and the readers, so it completes the same acceleration-structure work
/// without draining unrelated graphics or copy work; the legacy form is the
/// post-`cf00bba` shape (one targeted UAV barrier per structure in the wave,
/// one untargeted one before a batch). The two sites are `emit_blas_wave`'s
/// wave completion and `flush_blas_waves`' pre-batch barrier, both in
/// [`HwRtManager`].
const fn uses_enhanced_barriers(
    list7_available: bool,
    device_supported: bool,
    enabled: bool,
) -> bool {
    list7_available && device_supported && enabled
}

/// `LVINUX_HW_RT_ENHANCED_BARRIERS` (on unless `0`): whether a list that
/// exposes `ID3D12GraphicsCommandList7` takes the enhanced barrier form. `0`
/// forces the legacy shape for an A/B; the interface and the device's own
/// support are still required ([`uses_enhanced_barriers`]). Read once, as
/// every switch is.
fn enhanced_barriers_enabled() -> bool {
    crate::toggled!("LVINUX_HW_RT_ENHANCED_BARRIERS")
}

/// Whether the host device can record enhanced barriers, asked once and
/// cached by [`crate::host::place::enhanced_barriers`] (the
/// `D3D12_OPTIONS12` feature structure). Never makes the host: a command
/// list, and so a BLAS wave, cannot exist before the host does.
fn enhanced_barriers_supported() -> bool {
    crate::host::host_made().is_some_and(crate::host::place::enhanced_barriers)
}

/// The barrier decision both sites take, and the fallback's one warning: a
/// list that exposes `ID3D12GraphicsCommandList7` on a device without
/// enhanced barriers records the legacy shape (always legal), and the first
/// wave says why once.
fn enhanced_barriers_for(list7_available: bool) -> bool {
    let supported = enhanced_barriers_supported();
    let enabled = enhanced_barriers_enabled();
    if list7_available && enabled && !supported && !ENHANCED_FALLBACK_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            "hardware RT: the device does not support enhanced barriers; a list with \
             ID3D12GraphicsCommandList7 records the legacy barrier shape (LVINUX_HW_RT_ENHANCED_BARRIERS)"
        );
    }
    uses_enhanced_barriers(list7_available, supported, enabled)
}

/// One fallback warning per run for [`enhanced_barriers_for`].
static ENHANCED_FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);

/// A resource-targeted UAV barrier (the caller must keep `res` alive on the
/// command list via `list.keep(res)`), as ReTerry `cf00bba` uses for a wave:
/// one per structure completes its build without draining unrelated work.
fn uav_barrier_for(res: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a non-owning pointer kept alive by `list.keep` for
                // the command list's lifetime; the wrapper is not dropped.
                pResource: unsafe { std::mem::transmute_copy(res) },
            }),
        },
    }
}

impl HwRtManager {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let device5: ID3D12Device5 = device.cast()?;
        // CS 6.0 for `WaveActiveCountBits`/`WaveIsFirstLane`: one `g_stats`
        // atomic per wave instead of a groupshared counter and two barriers.
        let code = crate::host::compile(REMAP_HLSL, s!("remap"), s!("cs_6_0"))?;
        // The non-sampled frames' entry (`stamp == 0`): the same root
        // signature, no `g_used` mark and no `g_stats` atomics (ReTerry
        // `cc56c98`).
        let fast_code = crate::host::compile(REMAP_HLSL, s!("remap_fast"), s!("cs_6_0"))?;
        // SAFETY: compiled shaders carrying their own root signature.
        let (remap_root, remap_pso, remap_fast_pso) = unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
            let pso = |code: &[u8]| -> windows::core::Result<ID3D12PipelineState> {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
            };
            let remap = pso(&code)?;
            let fast = pso(&fast_code)?;
            (root, remap, fast)
        };
        let clamp_code = crate::host::compile(SANITIZE_HLSL, s!("clamp_ib"), s!("cs_5_1"))?;
        let copy_code = crate::host::compile(SANITIZE_HLSL, s!("copy_vb"), s!("cs_5_1"))?;
        // SAFETY: compiled shaders carrying the same root signature.
        let (sanitize_root, clamp_ib_pso, copy_vb_pso) = unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &clamp_code)?;
            let pso = |code: &[u8]| -> windows::core::Result<ID3D12PipelineState> {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
            };
            let clamp = pso(&clamp_code)?;
            let copy = pso(&copy_code)?;
            (root, clamp, copy)
        };
        let inactive = {
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: plain upload buffer creation, filled once through a map.
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_UPLOAD,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut res,
                )?;
                let buffer = res.ok_or_else(windows::core::Error::empty)?;
                let mut ptr = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut ptr))?;
                // NaN everywhere: nine vertex components, then the box.
                std::slice::from_raw_parts_mut(ptr.cast::<u32>(), 64).fill(NAN_BITS);
                buffer.Unmap(0, None);
                buffer
            }
        };

        // Build one valid 0-instance empty TLAS so unbound/missing TLAS slots
        // cleanly miss every ray without page faulting.
        let empty_tlas = Self::build_empty_tlas(device, &device5)?;
        // One 16-byte slot per postbuild answer in a batch: a full BLAS wave
        // (at most 4096 entries) pays one barrier pair, not one per structure.
        let postbuild = create_default_buffer(
            device,
            65536,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let stats = create_default_buffer(
            device,
            256,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let stats_rb = {
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: plain readback buffer creation + persistent map.
            let ok = unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut res,
                )
            }
            .is_ok();
            if ok && let Some(rb) = res {
                let mut ptr = std::ptr::null_mut();
                // SAFETY: valid readback buffer mapping.
                if unsafe { rb.Map(0, None, Some(&mut ptr)) }.is_ok() && !ptr.is_null() {
                    Some((rb, ptr.cast::<u32>() as *const u32))
                } else {
                    None
                }
            } else {
                None
            }
        };

        tracing::info!(
            tier = raytracing_tier(device).0,
            empty_tlas = format_args!("{:#x}", empty_tlas.gpu_va),
            "hardware DXR 1.1 RT manager initialized (LVINUX_HW_RT=1)"
        );

        Ok(HwRtManager {
            device: device.clone(),
            device5,
            remap_root,
            remap_pso,
            remap_fast_pso,
            sanitize_root,
            clamp_ib_pso,
            copy_vb_pso,
            inactive,
            leases: Mutex::new(LeasePool::new()),
            empty_tlas,
            as_map: RwLock::new(HashMap::new()),
            tlas_map: RwLock::new(Vec::new()),
            as_map_version: AtomicU64::new(1),
            shown: RwLock::new(HashMap::new()),
            blas_table: Mutex::new([CachedBlasTable::default(), CachedBlasTable::default()]),
            decoded_ibs: RwLock::new(HashMap::new()),
            validated_ibs: RwLock::new(HashMap::new()),
            pool: Mutex::new(ScratchPool {
                postbuild,
                stats,
                stats_rb,
            }),
            queue: Mutex::new(BlasQueue {
                budget: Budget::new(frame_caps()),
                waiting: Backlog::new(),
                demotes: HashMap::new(),
            }),
            lru: Mutex::new(BlasLru::new(BLAS_KEEP_FRAMES)),
            readbacks: Mutex::new(LeasePool::new()),
            blas_budget: Mutex::new((BLAS_BUDGET_LEAST, u64::MAX)),
        })
    }

    fn build_empty_tlas(
        device: &ID3D12Device,
        device5: &ID3D12Device5,
    ) -> windows::core::Result<Arc<HostAs>> {
        // The build is empty and the card finishes it in microseconds: a wait
        // this long means a removed device or a submission that will never
        // signal, either of which must fail the manager rather than hang the
        // thread that makes it.
        const WAIT_MS: u32 = 10_000;
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 0,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: 0,
            },
        };
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: valid inputs and out pointer.
        unsafe { device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
        let size = info.ResultDataMaxSizeInBytes.max(256);
        let buffer = create_default_buffer(
            device,
            size,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        name(&buffer, || "hwrt empty TLAS".to_owned());
        let scratch = create_default_buffer(
            device,
            info.ScratchDataSizeInBytes.max(256),
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        // SAFETY: one-shot build of empty TLAS on a temporary direct queue.
        let gpu_va = unsafe {
            let gpu_va = buffer.GetGPUVirtualAddress();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList4 =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
            list.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: gpu_va,
                    Inputs: inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                },
                None,
            );
            list.Close()?;
            let cl: ID3D12CommandList = list.cast()?;
            queue.ExecuteCommandLists(&[Some(cl)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            queue.Signal(&fence, 1)?;
            // An event wait, not a spin: a busy loop here burned a core and
            // could never end if the device was removed before the signal.
            let event = windows::Win32::System::Threading::CreateEventW(None, false, false, None)?;
            fence.SetEventOnCompletion(1, event)?;
            let waited = windows::Win32::System::Threading::WaitForSingleObject(event, WAIT_MS);
            let _ = windows::Win32::Foundation::CloseHandle(event);
            if waited != windows::Win32::Foundation::WAIT_OBJECT_0 {
                return Err(match device.GetDeviceRemovedReason() {
                    Err(error) => error,
                    Ok(()) => windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL),
                });
            }
            gpu_va
        };
        STATS[14].fetch_add(size, Ordering::Relaxed);
        Ok(Arc::new(HostAs {
            kind: AsKind::Tlas,
            buffer,
            gpu_va,
            size,
            allow_update: false,
            base_flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0,
            update_scratch: 0,
            geom_keys: Vec::new(),
            num_descs: 0,
            refs: Mutex::new(None),
            memory: None,
            // Built above, and waited for.
            built: Arc::new(AtomicBool::new(true)),
            build_token: AtomicU64::new(0),
            build_in: AtomicUsize::new(0),
            copied: AtomicBool::new(false),
        }))
    }

    /// A piece of card memory of at least `bytes` (unordered access, as a
    /// build's scratch and the instance remap's output need) that only
    /// `list` uses until it is reset after its last execution
    /// ([`LeasePool`]): its buffer and its GPU address.
    fn lease(&self, list: &HostList, bytes: u64) -> Option<(ID3D12Resource, u64)> {
        let bucket = LeasePool::<ID3D12Resource>::bucket(bytes);
        let spare = self.leases.lock().unwrap_or_else(|e| e.into_inner()).take(bucket);
        let buffer = match spare {
            Some(buffer) => buffer,
            None => {
                let made = create_default_buffer(
                    &self.device,
                    bucket,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )
                .ok()?;
                SANITY[4].fetch_add(1, Ordering::Relaxed);
                SANITY[5].fetch_add(bucket, Ordering::Relaxed);
                name(&made, || format!("hwrt scratch/work lease {bucket} bytes"));
                made
            }
        };
        // SAFETY: live resource.
        let gpu_va = unsafe { buffer.GetGPUVirtualAddress() };
        list.hold(Box::new(Lease { buffer: Some(buffer.clone()), bucket }));
        Some((buffer, gpu_va))
    }

    /// A readback buffer of at least `bytes` (copy destination) for one
    /// [`Feedback`], which gives it back: its buffer and size.
    fn readback(&self, bytes: u64) -> Option<(ID3D12Resource, u64)> {
        let bucket = LeasePool::<ID3D12Resource>::bucket(bytes);
        if let Some(buffer) = self.readbacks.lock().unwrap_or_else(|e| e.into_inner()).take(bucket) {
            return Some((buffer, bucket));
        }
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: plain readback buffer creation.
        unsafe {
            self.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bucket,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut res,
            )
        }
        .ok()?;
        res.map(|r| {
            // (a committed buffer too: the mapping-burst line counts it)
            BURST_MADE[0].fetch_add(1, Ordering::Relaxed);
            BURST_MADE[1].fetch_add(bucket, Ordering::Relaxed);
            (r, bucket)
        })
    }

    /// The BLAS budget (#3706): [`blas_budget`] of the card's local budget,
    /// looked at every [`BUDGET_LOOK_FRAMES`] frames.
    fn blas_budget_now(&self, frame: u64) -> u64 {
        let mut b = self.blas_budget.lock().unwrap_or_else(|e| e.into_inner());
        if b.1 == u64::MAX || frame.saturating_sub(b.1) >= BUDGET_LOOK_FRAMES {
            if let Some([local, ..]) = host().and_then(|h| h.video_memory()) {
                b.0 = blas_budget(local);
            }
            b.1 = frame;
            LRU[4].store(b.0, Ordering::Relaxed);
        }
        b.0
    }

    /// Past the BLAS budget, the least recently named BLASes go from the
    /// lookup table, down to [`BLAS_EVICT_DOWN_TO`] percent of it (#3706).
    /// Their memory stays while a TLAS or a list in flight holds it
    /// ([`BlasMemory`]); named again, they are built again (`blas_work`).
    /// Never one waiting, nor one without a request to build it from.
    fn evict_over_budget(&self, frame: u64, waiting: &std::collections::HashSet<u64>) {
        let budget = self.blas_budget_now(frame);
        let live: Vec<LiveBlas> = {
            let map = self.as_map.read().unwrap_or_else(|e| e.into_inner());
            let mut by_buffer: HashMap<usize, LiveBlas> = HashMap::new();
            for (&key, entry) in map.iter() {
                if entry.kind != AsKind::Blas || key == 0 {
                    continue;
                }
                by_buffer
                    .entry(Arc::as_ptr(entry) as usize)
                    .or_insert_with(|| LiveBlas { keys: Vec::new(), bytes: entry.size })
                    .keys
                    .push(key);
            }
            by_buffer.into_values().collect()
        };
        let total: u64 = live.iter().map(|b| b.bytes).sum();
        if total <= budget {
            return;
        }
        let excess = total - budget / 100 * BLAS_EVICT_DOWN_TO;
        let mut lru = self.lru.lock().unwrap_or_else(|e| e.into_inner());
        let victims = lru.victims(frame, &live, excess, BLAS_EVICT_PER_FRAME, |k| waiting.contains(&k));
        if victims.is_empty() {
            return;
        }
        let mut map = self.as_map.write().unwrap_or_else(|e| e.into_inner());
        let mut gone = Vec::new();
        let mut victim_keys = Vec::new();
        for i in victims {
            let b = &live[i];
            victim_keys.extend(b.keys.iter().copied());
            let mut bytes = 0;
            for &key in &b.keys {
                if let Some(entry) = map.get(&key)
                    && entry.kind == AsKind::Blas
                {
                    if let Some(m) = &entry.memory {
                        m.evicted.store(true, Ordering::Relaxed);
                    }
                    bytes = entry.size;
                    gone.push(map.remove(&key));
                    lru.evict(key);
                    LRU[0].fetch_add(1, Ordering::Relaxed);
                }
            }
            LRU[1].fetch_add(bytes, Ordering::Relaxed);
        }
        drop(map);
        let keys: std::collections::HashSet<u64> = victim_keys.into_iter().collect();
        self.hide(|k| keys.contains(&k));
        drop(lru);
        self.as_map_version.fetch_add(1, Ordering::Release);
        // (Dropped out of the locks: each structure retires past the fences.)
        drop(gone);
    }

    /// `bytes` of [`Work`] (16-byte aligned): a new piece when the one being
    /// filled is full. Its GPU address.
    fn work(&self, list: &HostList, work: &mut Work, bytes: u64) -> Option<u64> {
        let bytes = bytes.next_multiple_of(16);
        if let Some((buffer, va, cap)) = &work.piece
            && work.used + bytes <= *cap
        {
            let (buffer, at) = (buffer.clone(), va + work.used);
            work.used += bytes;
            if !work.touched.iter().any(|b| b.as_raw() == buffer.as_raw()) {
                work.touched.push(buffer);
            }
            return Some(at);
        }
        let size = bytes.max(4 << 20);
        let (buffer, va) = self.lease(list, size)?;
        work.piece = Some((buffer.clone(), va, LeasePool::<ID3D12Resource>::bucket(size)));
        work.used = bytes;
        work.touched.push(buffer);
        Some(va)
    }
    /// One of `SANITIZE_HLSL`'s copies (`which`: `1` = `clamp_ib`, `2` =
    /// `copy_vb`): `count` threads from `src` (any 4-byte aligned card
    /// address) to `dst` (16-byte aligned). The root signature and PSO are
    /// bound only when the batch has not bound them already
    /// ([`Work::sanitize_pso`]).
    #[allow(clippy::too_many_arguments)]
    fn sanitize(
        &self,
        list4: &ID3D12GraphicsCommandList4,
        work: &mut Work,
        which: u8,
        pso: &ID3D12PipelineState,
        src: u64,
        dst: u64,
        count: u32,
        limit: u32,
        mode: u32,
    ) {
        let params: [u32; 4] = [count, limit, (src & 15) as u32, mode];
        // SAFETY: open list; the source is a shadow kept on the list, the
        // destination a lease it holds; the title's binding is set again
        // after it (`bound`).
        unsafe {
            if work.sanitize_pso == 0 {
                list4.SetComputeRootSignature(&self.sanitize_root);
            }
            if work.sanitize_pso != which {
                list4.SetPipelineState(pso);
                work.sanitize_pso = which;
            }
            list4.SetComputeRoot32BitConstants(0, 4, params.as_ptr().cast(), 0);
            list4.SetComputeRootShaderResourceView(1, src & !15);
            list4.SetComputeRootUnorderedAccessView(2, dst);
            list4.Dispatch(count.div_ceil(64), 1, 1);
        }
    }

    /// A geometry that cannot be given, inactive in its place (NaN vertices
    /// or box), so the geometries after it keep their `GeometryIndex`.
    fn inactive_geometry(&self, triangles: bool, flags: u32) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        SANITY[2].fetch_add(1, Ordering::Relaxed);
        // SAFETY: live resource.
        let at = unsafe { self.inactive.GetGPUVirtualAddress() };
        if triangles {
            D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32),
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: 0,
                        IndexFormat: DXGI_FORMAT_UNKNOWN,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: 0,
                        VertexCount: 3,
                        IndexBuffer: 0,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: at, StrideInBytes: 12 },
                    },
                },
            }
        } else {
            D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32),
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    AABBs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                        AABBCount: 1,
                        AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: at + 64, StrideInBytes: 24 },
                    },
                },
            }
        }
    }

    /// Allocates or reuses a `HostAs` buffer for `console_va`.
    /// Never overwrites a buffer shared with a compacted/cloned copy: a
    /// copied TLAS ([`HostAs::copied`]), or a BLAS another holder's `Arc`
    /// names ([`may_reuse_in_place`]).
    #[allow(clippy::too_many_arguments)]
    fn alloc_or_reuse_as(
        &self,
        console_va: u64,
        kind: AsKind,
        size: u64,
        allow_update: bool,
        base_flags: i32,
        update_scratch: u64,
        geom_keys: Vec<GeomKey>,
        num_descs: u32,
        force_new: bool,
    ) -> Option<Arc<HostAs>> {
        let need = size.max(256).next_multiple_of(256);
        let fresh = match kind {
            AsKind::Tlas => tlas_fresh(),
            AsKind::Blas => blas_fresh(),
        };
        if reuse_in_place(force_new, fresh) {
            let map = self.as_map.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&console_va)
                && existing.kind == kind
                && existing.size >= need
                && (kind == AsKind::Tlas
                    || (existing.allow_update == allow_update
                        && existing.base_flags == base_flags
                        && existing.update_scratch == update_scratch
                        && existing.num_descs == num_descs
                        && existing.geom_keys == geom_keys))
                && may_reuse_in_place(
                    kind,
                    existing.copied.load(Ordering::Acquire),
                    Arc::strong_count(existing),
                )
            {
                return Some(existing.clone());
            }
        }
        // Round TLAS capacity up to a power of two so per-frame instance count
        // fluctuations reuse the same VRAM buffer and host GPU VA in place.
        let want = if kind == AsKind::Tlas {
            // (4 MB, some 20,000 instances: one that grows takes a new buffer, and lists in flight
            // may read the slot that names it by then, before it is built.)
            need.next_power_of_two().max(4 << 20)
        } else {
            need
        };
        // `LVINUX_AS_POOL=1`: the smallest retired TLAS buffer big enough
        // before making one ([`as_pool_asks`]). It left the pool only after
        // the retire queue's fence and burial lag, so no submission in flight
        // can name it; its real size becomes the entry's, so an in-place
        // rebuild later may use it whole. The BLASes its last build may name
        // come with it ([`PooledAs`]) and stay held until this build's table
        // replaces them.
        let pooled = if as_pool_asks(as_pool(), kind) { as_pool_take(kind, want) } else { None };
        let i = kind_index(kind);
        let (buffer, alloc_size, refs) = match pooled {
            Some((size, buffer, refs)) => {
                // A reuse makes no mapping: counted apart from the makes.
                BURST_REUSED[i].fetch_add(1, Ordering::Relaxed);
                (buffer, size, refs)
            }
            None => {
                let buffer = create_default_buffer(
                    &self.device,
                    want,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                )
                .ok()?;
                // (the total is counted in `create_default_buffer`; this is
                // the AS part of the mapping-burst split)
                BURST_AS[i][0].fetch_add(1, Ordering::Relaxed);
                BURST_AS[i][1].fetch_add(want, Ordering::Relaxed);
                if as_pool() {
                    // `ASMADE` (the report line): every fresh buffer, of
                    // either kind, is what create/delete churn is made of.
                    AS_POOL_MADE[i].fetch_add(1, Ordering::Relaxed);
                }
                (buffer, want, None)
            }
        };
        name(&buffer, || format!("hwrt {kind:?} for console {console_va:#x}"));
        // SAFETY: live resource.
        let gpu_va = unsafe { buffer.GetGPUVirtualAddress() };
        STATS[14].fetch_add(alloc_size, Ordering::Relaxed);
        let entry = Arc::new(HostAs {
            kind,
            buffer,
            gpu_va,
            size: alloc_size,
            allow_update,
            base_flags,
            update_scratch,
            geom_keys,
            num_descs,
            refs: Mutex::new(refs),
            memory: (kind == AsKind::Blas).then(|| Arc::new(BlasMemory::new(alloc_size, &LEDGER))),
            built: Arc::new(AtomicBool::new(false)),
            build_token: AtomicU64::new(0),
            build_in: AtomicUsize::new(0),
            copied: AtomicBool::new(false),
        });
        let replaced = {
            let mut map = self.as_map.write().unwrap_or_else(|e| e.into_inner());
            // A second recording thread may have mapped a reusable TLAS at
            // this address between the read above and this write (lists are
            // recorded on several threads): take it rather than replace it,
            // so the descriptors that already name its buffer keep a buffer
            // that is built, not a fresh unbuilt one (Darner `353404b`). The
            // entry just made is dropped on return, which stages its buffer
            // back when the AS pool is on ([`HostAs`]'s `Drop`).
            if kind == AsKind::Tlas
                && !force_new
                && !fresh
                && let Some(existing) = map.get(&console_va)
                && existing.kind == AsKind::Tlas
                && existing.size >= need
                && !existing.copied.load(Ordering::Acquire)
            {
                return Some(existing.clone());
            }
            let replaced_tlas =
                map.insert(console_va, entry.clone()).is_some_and(|old| old.kind == AsKind::Tlas);
            // The mirror names the new buffer, not the one the entry it
            // replaced held, under the same write lock: a per-draw lookup
            // never sees the map's new entry beside the mirror's old buffer
            // (ReTerry `cc56c98`). A console address that is now a BLAS has
            // no top level to name. The replaced buffer is retired past the
            // fences below, as the pool would have staged it.
            if kind == AsKind::Tlas {
                let slot = TlasSlot { buffer: entry.buffer.clone(), sig: None };
                let mut tlas = self.tlas_map.write().unwrap_or_else(|e| e.into_inner());
                mirror_put(&mut tlas, console_va, entry.gpu_va, slot)
            } else if replaced_tlas {
                let mut tlas = self.tlas_map.write().unwrap_or_else(|e| e.into_inner());
                mirror_remove(&mut tlas, console_va)
            } else {
                None
            }
        };
        if let Some(old) = replaced {
            retire_resource(old.buffer);
        }
        if skip_unchanged_blas() {
            // A new buffer at this address is not what the last build left
            // (a build that runs records its own key after this).
            self.lru.lock().unwrap_or_else(|e| e.into_inner()).built.remove(&console_va);
        }
        if kind == AsKind::Blas {
            self.as_map_version.fetch_add(1, Ordering::Release);
        } else {
            crate::descriptor::refresh_tlas_views(console_va, entry.gpu_va, &entry.buffer);
        }
        Some(entry)
    }

    /// Populates `dst_ptr` (write-combined `UPLOAD` buffer of `cap` `[u64; 2]`
    /// slots) with a linear-probing `console_blas_va -> host_blas_va` hash
    /// table. Rebuilds the table in cached CPU RAM only when `as_map_version`
    /// changes, then issues one sequential write-only `memcpy` into WC memory.
    ///
    /// With `want_feedback` false (three frames of four when
    /// `LVINUX_HW_RT_FEEDBACK_STRIDE=1`; never unset) the `queue.waiting` and
    /// `lru.evicted` entries are left out of the table altogether, and the
    /// `active_slots` scan with them: a name for one is not written at all
    /// (a hash miss in [`REMAP_HLSL`] already outputs `VA = 0, InstanceMask =
    /// 0`), never the stale host address of a buffer the LRU let go, so the
    /// table is smaller and its WC upload shorter (ReTerry v0.9.0 `6161d06`,
    /// `hwrt.rs:3762`). Each shape has a cache of its own (the index is
    /// `want_feedback`). The BLASes the table names are held either way
    /// ([`BlasRefs`]).
    fn fill_blas_table(&self, cap: u32, want_feedback: bool, dst_ptr: *mut [u64; 2]) -> Arc<BlasRefs> {
        let ver = self.as_map_version.load(Ordering::Acquire);
        let mut tables = self.blas_table.lock().unwrap_or_else(|e| e.into_inner());
        let cached = &mut tables[usize::from(want_feedback)];
        if cached.version != ver
            || cached.cap != cap
            || cached.entries.len() != cap as usize
            || cached.refs.is_none()
        {
            // Those waiting for their build, and those evicted (#3706): on a
            // feedback frame, host address 0 and masked; an evicted one named
            // is marked, and built again. The other frames still need the set
            // to leave a shown entry out; they write no dummy for it
            // (ReTerry v0.9.0 `6161d06`, `hwrt.rs:3762`).
            let mut waiting: std::collections::HashSet<u64> = {
                let queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                let waiting = queue.waiting.keys().collect();
                drop(queue);
                waiting
            };
            waiting.extend(self.lru.lock().unwrap_or_else(|e| e.into_inner()).evicted.keys().copied());
            let map = self.shown.read().unwrap_or_else(|e| e.into_inner());
            let mut live = Vec::new();
            let mut entries_of = Vec::new();
            for (&c_va, entry) in map.iter() {
                if c_va == 0 {
                    continue;
                }
                // Not ready in any shape: the feedback table writes the
                // `[c_va, 0]` dummy (so the card can mark it), the others
                // write nothing and the shader's miss clears VA and mask.
                // Never a stale host address, which the dummy's 0 rules out.
                if !want_feedback && waiting.contains(&c_va) {
                    continue;
                }
                live.push((c_va, entry.gpu_va));
                entries_of.push(entry);
            }
            let none_waiting = std::collections::HashSet::new();
            let (entries, named) = table_entries(
                cap,
                &live,
                if want_feedback { &waiting } else { &none_waiting },
            );
            let active_slots: Vec<(u32, u64)> = if want_feedback {
                entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e[0] != 0)
                    .map(|(i, e)| (i as u32, e[0]))
                    .collect()
            } else {
                Vec::new()
            };
            // What the content skip names again ([`name_kept_top_level`]):
            // the sampled table's slots [`Feedback`] scans (the waiting
            // dummies among them, as before), or — on a frame that samples
            // nothing — the entries the table inserted, `named`'s places in
            // `live`. The unsampled shape has no dummies (its waiting are
            // masked by the shader's miss and named by their own request,
            // [`BlasLru::asked`]) and no mark, but its keys are the ones its
            // kept top level resolves through.
            let keys: Vec<u64> = if want_feedback {
                active_slots.iter().map(|&(_, key)| key).collect()
            } else {
                named.iter().map(|&i| live[i].0).collect()
            };
            let mut held = Vec::with_capacity(named.len());
            let mut memory = Vec::with_capacity(named.len());
            for i in named {
                held.push(entries_of[i].buffer.clone());
                if let Some(m) = &entries_of[i].memory {
                    memory.push(m.clone());
                }
            }
            drop(entries_of);
            drop(map);
            cached.entries = entries;
            cached.version = ver;
            cached.cap = cap;
            // The snapshot it replaces may still be held by TLASes: retired
            // with them.
            if let Some(old) = cached.refs.replace(Arc::new(BlasRefs {
                held,
                memory,
                cap: cap as usize,
                active_slots,
                keys,
            })) {
                retire(old);
            }
        }
        // SAFETY: `dst_ptr` points to `cap` writable `[u64; 2]` slots from `plane_upload`.
        unsafe {
            std::ptr::copy_nonoverlapping(cached.entries.as_ptr(), dst_ptr, cap as usize);
        }
        cached.refs.clone().unwrap_or_default()
    }

    /// What top levels submitted from `list` on may name at these console addresses: from when
    /// `list` is submitted, behind what is recorded in it so far.
    fn show(&self, list: &HostList, items: Vec<(u64, Shown)>) {
        if items.is_empty() {
            return;
        }
        list.at_submit(move || {
            let Some(mgr) = manager() else { return };
            let mut old = Vec::new();
            let mut changed = false;
            {
                let mut shown = mgr.shown.write().unwrap_or_else(|e| e.into_inner());
                for (va, new) in &items {
                    if shown.get(va).is_some_and(|s| s.gpu_va == new.gpu_va) {
                        continue;
                    }
                    changed = true;
                    old.extend(shown.insert(*va, new.clone()));
                }
            }
            if changed {
                mgr.as_map_version.fetch_add(1, Ordering::Release);
            }
            if !old.is_empty() {
                retire(old);
            }
        });
    }

    /// From when `list` is submitted, top levels are given for `dest` what they are for `src`
    /// then.
    fn show_copy(&self, list: &HostList, dest: u64, src: u64) {
        list.at_submit(move || {
            let Some(mgr) = manager() else { return };
            let mut shown = mgr.shown.write().unwrap_or_else(|e| e.into_inner());
            let Some(new) = shown.get(&src).cloned() else { return };
            if shown.get(&dest).is_some_and(|s| s.gpu_va == new.gpu_va) {
                return;
            }
            let old = shown.insert(dest, new);
            drop(shown);
            mgr.as_map_version.fetch_add(1, Ordering::Release);
            if let Some(old) = old {
                retire(old);
            }
        });
    }

    /// No top level names these addresses any more.
    fn hide(&self, gone: impl Fn(u64) -> bool) {
        let mut shown = self.shown.write().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<u64> = shown.keys().copied().filter(|&k| gone(k)).collect();
        let old: Vec<Shown> = keys.iter().filter_map(|k| shown.remove(k)).collect();
        drop(shown);
        if !old.is_empty() {
            retire(old);
        }
    }

    /// Looks up or decodes a title meshlet index buffer (`IndexFormat == 53`)
    /// into a cached host `UPLOAD` buffer (in system RAM under `no_upload_hvv`),
    /// avoiding repeated CPU decodes on per-frame skinned BLAS updates.
    /// With [`meshlet_check`] a decode found is used only while title memory
    /// holds the bytes it came from, else decoded again in its place. Also
    /// gives the stamp of the bytes decoded (0 without the check), which a
    /// refit's topology must find the same ([`refit_topology`]).
    fn cached_meshlet_ib(
        &self,
        list: &HostList,
        ib_va: u64,
        icount: u32,
        vertex_count: u32,
        flip_winding: bool,
    ) -> Option<(u64, u32, u64)> {
        let ib_aligned = ib_va & !3;
        let key = (ib_aligned, icount, vertex_count, flip_winding);
        let frame = crate::frame::current();
        let found = {
            let cache = self.decoded_ibs.read().unwrap_or_else(|e| e.into_inner());
            cache.get(&key).cloned()
        };
        if let Some(entry) = found {
            // The title writes a meshlet buffer before it records the builds
            // that read it, not between two of a frame: one look a frame.
            // Check the 16-byte header every frame (fast stack read, catches
            // reused addresses immediately) and run the full-buffer stamp every
            // MESHLET_FULL_RECHECK_FRAMES frames (or every frame if `always`).
            let still = if !meshlet_check() {
                true
            } else if entry.checked_at.load(Ordering::Relaxed) == frame {
                MESHLET_LOOKS[0].fetch_add(1, Ordering::Relaxed);
                true
            } else {
                let header = title_bytes_fixed::<16>(ib_aligned);
                let need_full = meshlet_check_always()
                    || frame.saturating_sub(entry.full_checked_at.load(Ordering::Relaxed))
                        >= MESHLET_FULL_RECHECK_FRAMES;
                // Look at the bytes only once the header says this is still
                // the decode's memory.
                let now_stamp = if need_full && header == Some(entry.head16) {
                    meshlet_stamp(ib_va, entry.source)
                } else {
                    None
                };
                if meshlet_entry_counted(&entry.head16, header, need_full, now_stamp, entry.stamp) {
                    entry.checked_at.store(frame, Ordering::Relaxed);
                    if need_full {
                        entry.full_checked_at.store(frame, Ordering::Relaxed);
                    }
                    MESHLET_LOOKS[1].fetch_add(1, Ordering::Relaxed);
                    true
                } else {
                    MESHLET_LOOKS[2].fetch_add(1, Ordering::Relaxed);
                    false
                }
            };
            if still {
                list.keep(&entry.buffer);
                return Some((entry.gpu_va, entry.icount, entry.stamp));
            }
        }
        let head16 = title_bytes_fixed::<16>(ib_aligned)?;
        let mut bytes = Vec::new();
        let (_, decoded_icount, source, stamp) = decode_title_meshlet_ib(
            ib_va,
            icount,
            vertex_count,
            flip_winding,
            meshlet_check(),
            &mut bytes,
        )?;
        STATS[15].fetch_add(bytes.len() as u64, Ordering::Relaxed);
        let width = (bytes.len() as u64).max(256).next_multiple_of(256);
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: plain committed UPLOAD buffer creation + one-shot fill + Unmap.
        let entry = unsafe {
            self.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_UPLOAD,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: width,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut res,
                )
                .ok()?;
            let buffer = res?;
            let mut ptr = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut ptr)).ok()?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            buffer.Unmap(0, None);
            let gpu_va = buffer.GetGPUVirtualAddress();
            Arc::new(DecodedIb {
                buffer,
                gpu_va,
                icount: decoded_icount,
                source,
                head16,
                stamp,
                checked_at: AtomicU64::new(frame),
                full_checked_at: AtomicU64::new(frame),
            })
        };
        list.keep(&entry.buffer);
        let ret = (entry.gpu_va, entry.icount, entry.stamp);
        // A decode the check could not stamp (a span beyond what a stamp
        // copies) is not trusted to a cache key it cannot validate: the
        // geometry is built again instead.
        if !meshlet_check() || stamp != 0 {
            let mut cache = self.decoded_ibs.write().unwrap_or_else(|e| e.into_inner());
            cache.insert(key, entry);
        }
        STATS[9].fetch_add(1, Ordering::Relaxed);
        Some(ret)
    }

    fn emit_blas_wave(
        &self,
        list: &HostList,
        list4: &ID3D12GraphicsCommandList4,
        wave: &mut Vec<ReadyBlas<'_>>,
        wave_scratch: u64,
    ) {
        if wave.is_empty() {
            return;
        }
        // The wave's own scratch: no other list, nor another execution of
        // this one in flight, builds in it.
        let Some((_, scratch_base)) = self.lease(list, wave_scratch) else {
            wave.clear();
            return;
        };
        // The wave's completion: one targeted UAV barrier per structure when
        // the list takes the legacy form (ReTerry `cf00bba`), a single global
        // barrier when it takes the enhanced one (ReTerry `7645e47`).
        let list7 = list.list7();
        let enhanced = enhanced_barriers_for(list7.is_some());
        let mut uav_barriers: Vec<D3D12_RESOURCE_BARRIER> = if enhanced {
            Vec::new()
        } else {
            Vec::with_capacity(wave.len())
        };

        for r in wave.iter() {
            list.keep(&r.dest_as.buffer);
            if !enhanced {
                uav_barriers.push(uav_barrier_for(&r.dest_as.buffer));
            }
            if let Some(ref src) = r.src_as {
                list.keep(&src.buffer);
            }
            let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                Flags: r.flags,
                NumDescs: r.geoms.len() as u32,
                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                    pGeometryDescs: r.geoms.as_ptr(),
                },
            };


            // SAFETY: open list, live resources kept on `list`, disjoint scratch slices.
            unsafe {
                list4.BuildRaytracingAccelerationStructure(
                    &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: r.dest_as.gpu_va,
                        Inputs: inputs,
                        SourceAccelerationStructureData: r.source_gpu_va,
                        ScratchAccelerationStructureData: scratch_base + r.scratch_off,
                    },
                    None,
                );
            }
        }
        // Complete all concurrent BLAS builds/refits in this wave without
        // draining unrelated graphics or copy work, when the list takes
        // enhanced barriers (ReTerry `7645e47`): the writers are the BLAS
        // builds, the readers every shading stage (the traces), later builds
        // and refits (a wave's AS may be another's source), AS copies and
        // postbuild-info emits. The targeted barriers above complete them too
        // on the legacy path (ReTerry `cf00bba`).
        match (list7, enhanced) {
            (Some(list7), true) => {
                let gb = [D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
                    SyncAfter: D3D12_BARRIER_SYNC_ALL_SHADING
                        | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                        | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                        | D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO,
                    AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
                    AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
                }];
                let group = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: gb.as_ptr() },
                };
                // SAFETY: open list; `gb` outlives the call.
                unsafe { list7.Barrier(&[group]) };
            }
            // SAFETY: open list, every `dest_as.buffer` is kept on `list`.
            _ => unsafe { list4.ResourceBarrier(&uav_barriers) },
        }
        STATS[11].fetch_add(1, Ordering::Relaxed);

        self.show(list, wave.iter().map(|r| (r.dest_va, r.dest_as.shown())).collect());
        // The builds this list records: a copy later in it may alias their
        // buffers now, their commands run first ([`copy_may_alias`]).
        for r in wave.iter() {
            note_build_recorded(list, &r.dest_as);
        }
        // From when this list is submitted, a build of this wave may be a
        // refit's source ([`refit_sources_built`]): until then the buffer
        // holds whatever it last did (nothing, for a new one).
        let built: Vec<Arc<AtomicBool>> = wave.iter().map(|r| r.dest_as.built.clone()).collect();
        list.at_submit(move || {
            for b in &built {
                b.store(true, Ordering::Release);
            }
        });
        // A rehydrate's material is kept only now: this wave holds its
        // scratch lease, so these are builds the list records. A wave the
        // lease above dropped records none, and its materials die with it;
        // a prepared build that never reached a wave keeps nothing either.
        // The store runs as the list is submitted: a list the title never
        // submits records a build that never ran, and an in-place reuse
        // would leave the address holding the previous build's bytes.
        let materials: Vec<(Arc<HostAs>, RehydrateKeyed)> = wave
            .iter_mut()
            .filter_map(|r| r.rehydrate.take().map(|keyed| (r.dest_as.clone(), keyed)))
            .collect();
        if !materials.is_empty() {
            // `at_submit` wants an `Fn`: the materials are taken out of
            // their slot, so a second run keeps nothing.
            let slot = Mutex::new(materials);
            list.at_submit(move || {
                let materials = std::mem::take(&mut *slot.lock().unwrap_or_else(|e| e.into_inner()));
                for (kept, keyed) in materials {
                    rehydrate_keep(keyed, &kept);
                }
            });
        }
        let mut builds = 0u64;
        let mut refits = 0u64;
        let mut fallbacks = 0u64;
        let mut pb_items: Vec<(u64, u64, &[(u64, u32)])> = Vec::new();
        // The reuse keys this wave's builds leave, applied as the list is
        // submitted ([`LruKey`]); empty with `LVINUX_SKIP_UNCHANGED_BLAS` off.
        let mut lru_keys: Vec<(u64, Weak<HostAs>, LruKey)> = Vec::new();
        for mut r in wave.drain(..) {
            let lru_key = std::mem::replace(&mut r.lru_key, LruKey::Off);
            if !matches!(lru_key, LruKey::Off) {
                lru_keys.push((r.dest_va, Arc::downgrade(&r.dest_as), lru_key));
            }
            if !r.postbuild.is_empty() {
                // One barrier pair for the whole wave, not one per structure.
                pb_items.push((r.dest_as.gpu_va, r.dest_as.size, r.postbuild));
            }
            // `LVINUX_RT_FAST_TRACE`'s per-kind counts: a fallback full
            // build that took an update request counts as an update, as
            // gimmzy's `(false, true, _)` kind does.
            rt_built(false, r.title_flags, r.is_refit || r.was_update_req);
            if r.is_refit {
                refits += 1;
            } else if r.was_update_req {
                fallbacks += 1;
            } else {
                builds += 1;
            }
        }
        if !lru_keys.is_empty() {
            // The reuse keys are applied as the list is submitted, beside
            // `HostAs::built` above: a build merely recorded has not produced
            // the structure its key claims ([`LruKey`]). The lookup table
            // must still name the very entry the build was recorded into: an
            // entry allocated anew at the address means this build wrote a
            // buffer that no longer lives there, and a key installed for the
            // address would describe another buffer's bytes. A list the
            // title resets without submitting applies nothing, leaving the
            // key of the build whose bytes are still at the address.
            let keys = Mutex::new(lru_keys);
            list.at_submit(move || {
                // `at_submit` wants an `Fn`: the keys are taken, so a second
                // run (which no path makes) applies nothing.
                let keys = std::mem::take(&mut *keys.lock().unwrap_or_else(|e| e.into_inner()));
                if keys.is_empty() {
                    return;
                }
                let Some(mgr) = manager() else { return };
                // `lru` before `as_map`, the order `evict_over_budget` takes
                // them (it holds `lru` while it removes the victims).
                let mut lru = mgr.lru.lock().unwrap_or_else(|e| e.into_inner());
                let map = mgr.as_map.read().unwrap_or_else(|e| e.into_inner());
                for (dest_va, entry, action) in keys {
                    let ours = entry
                        .upgrade()
                        .is_some_and(|entry| map.get(&dest_va).is_some_and(|current| Arc::ptr_eq(current, &entry)));
                    apply_key(&mut lru, dest_va, ours, action);
                }
            });
        }
        if !pb_items.is_empty() {
            self.emit_postbuild_batch(list, list4, &pb_items);
        }
        if builds > 0 {
            STATS[0].fetch_add(builds, Ordering::Relaxed);
        }
        if refits > 0 {
            STATS[1].fetch_add(refits, Ordering::Relaxed);
        }
        if fallbacks > 0 {
            STATS[10].fetch_add(fallbacks, Ordering::Relaxed);
        }
    }

    fn flush_blas_batch(
        &self,
        list: &HostList,
        list4: &ID3D12GraphicsCommandList4,
        stage: &mut Vec<u8>,
        late: &mut Vec<LateFill>,
        prepared: &mut Vec<PreparedBlas<'_>>,
        work: &mut Work,
    ) {
        if prepared.is_empty() {
            stage.clear();
            late.clear();
            // A sanitise dispatch whose build was abandoned still leaves the
            // batch's pipeline bound: bind both again next time.
            work.sanitize_pso = 0;
            return;
        }
        // The sanitised copies, written by `SANITIZE_HLSL` in unordered
        // access, are read by the builds as their inputs: readable for them
        // (the transition waits for the writes), unordered access again after.
        let touched = std::mem::take(&mut work.touched);
        let to_read: Vec<D3D12_RESOURCE_BARRIER> = touched
            .iter()
            .map(|b| {
                crate::host::transition(
                    b,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )
            })
            .collect();
        if !to_read.is_empty() {
            // SAFETY: open list, pieces the list holds.
            unsafe { list4.ResourceBarrier(&to_read) };
        }
        self.flush_blas_waves(list, list4, stage, late, prepared);
        let to_uav: Vec<D3D12_RESOURCE_BARRIER> = touched
            .iter()
            .map(|b| {
                crate::host::transition(
                    b,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )
            })
            .collect();
        if !to_uav.is_empty() {
            // SAFETY: as above.
            unsafe { list4.ResourceBarrier(&to_uav) };
        }
        // What the sanitize dispatches bound is no longer known after the
        // flush: the next batch binds the root signature and PSO again
        // (ReTerry `7645e47`).
        work.sanitize_pso = 0;
    }

    fn flush_blas_waves(
        &self,
        list: &HostList,
        list4: &ID3D12GraphicsCommandList4,
        stage: &mut Vec<u8>,
        late: &mut Vec<LateFill>,
        prepared: &mut Vec<PreparedBlas<'_>>,
    ) {
        let stage_base = if !stage.is_empty() {
            let bytes = std::mem::take(stage);
            let fills = std::mem::take(late);
            let len = bytes.len() as u64;
            let Some(buf) = list.plane_upload(len, (0, 0), move |dst| {
                // SAFETY: `plane_upload` allocated `len` writable bytes, and
                // each late region was reserved inside them.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
                    for fill in &fills {
                        fill.fill(dst as *mut u8);
                    }
                }
            }) else {
                prepared.clear();
                return;
            };
            list.keep(&buf);
            // SAFETY: live upload buffer kept on `list`.
            unsafe { buf.GetGPUVirtualAddress() }
        } else {
            0
        };

        // A late meshlet decode stamped the bytes it read as the list was
        // submitted: that stamp is part of the topology a refit must find the
        // same (a buffer the title wrote anew at the same address is another
        // topology). A fill that gave no stamp (unreadable, or too large a
        // span) forces a build rather than trusting a stale address.
        for pb in prepared.iter_mut() {
            for (gi, index_buffer, slot) in std::mem::take(&mut pb.late_stamps) {
                match late_topology(index_buffer, slot.load(Ordering::Relaxed)) {
                    Some(topology) => pb.topology[gi] = topology,
                    None => pb.refit_safe = false,
                }
            }
        }

        let uav_barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            ..Default::default()
        };
        // Ensure prior skinning/compute writes to VBs/IBs and prior BLAS builds
        // are visible to this batch, without stalling unrelated graphics/copy
        // work when the list takes enhanced barriers (ReTerry `7645e47`): the
        // writers are every shading stage and earlier BLAS builds, the readers
        // this batch's builds (their inputs as shader resources, their sources
        // as acceleration structures).
        let list7 = list.list7();
        if let (Some(list7), true) = (list7, enhanced_barriers_for(list7.is_some())) {
            let gb = [D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING
                    | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
                SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                    | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
                AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE
                    | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
            }];
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: gb.as_ptr() },
            };
            // SAFETY: open list; `gb` outlives the call.
            unsafe { list7.Barrier(&[group]) };
        } else {
            // SAFETY: open list.
            unsafe { list4.ResourceBarrier(&[uav_barrier]) };
        }

        const ALLOW_UPDATE: i32 =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0;
        const ALLOW_COMPACT: i32 =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0;
        const PERFORM_UPDATE: i32 =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0;
        // Cap per-wave scratch at 32 MiB so huge static rehydrate bursts stay
        // VRAM-friendly while per-frame dynamic refit batches run in 1 wave.
        const MAX_WAVE_SCRATCH: u64 = 32 << 20;

        let refit_on = blas_refit_enabled();
        let mut wave: Vec<ReadyBlas<'_>> = Vec::with_capacity(prepared.len());
        let mut wave_scratch = 0u64;

        for pb in prepared.drain(..) {
            let key = pb.key;
            let mut host_geoms = pb.geoms;
            if stage_base != 0 {
                for (gi, kind) in pb.patches {
                    // SAFETY: patched entries are always `TRIANGLES` descriptors.
                    let tri = unsafe { &mut host_geoms[gi].Anonymous.Triangles };
                    match kind {
                        1 => tri.VertexBuffer.StartAddress += stage_base,
                        2 => tri.IndexBuffer += stage_base,
                        3 => tri.Transform3x4 += stage_base,
                        _ => {}
                    }
                }
            }
            let geom_keys = geom_keys_from_descs(&host_geoms, &pb.topology, &pb.index_vas);
            // If the title requested PERFORM_UPDATE, ensure ALLOW_UPDATE is set
            // so even a first-time fallback rebuild is refittable on subsequent frames.
            let mut cur_base_flags = pb.flags.0 & !PERFORM_UPDATE;
            if pb.was_update_req {
                cur_base_flags |= ALLOW_UPDATE;
            }

            // Attempt a spec-compliant DXR 1.1 BLAS PERFORM_UPDATE refit when
            // source exists with ALLOW_UPDATE, identical base flags, and exact
            // geometry topology parity (no PrebuildInfo COM call needed!).
            let refit_match: Option<(Arc<HostAs>, Arc<HostAs>, i32, u64)> = if pb.was_update_req
                && refit_on
                && pb.source_va != 0
                && pb.refit_safe
            {
                enum RefitPlan {
                    Ready(Arc<HostAs>, Arc<HostAs>, i32, u64),
                    AllocDest(Arc<HostAs>),
                    None,
                }
                let plan = {
                    let map = self.as_map.read().unwrap_or_else(|e| e.into_inner());
                    if let Some(src_entry) = map.get(&pb.source_va)
                        && src_entry.kind == AsKind::Blas
                        && source_built(src_entry)
                        && src_entry.allow_update
                        && src_entry.update_scratch > 0
                        && (cur_base_flags & !ALLOW_COMPACT)
                            == (src_entry.base_flags & !ALLOW_COMPACT)
                    {
                        if src_entry.geom_keys != geom_keys {
                            // The source was built from an index buffer the
                            // title has since rewritten at the same address:
                            // a refit would read the old triangles. Counted
                            // ([`note_refit_topology_refusal`]) and built
                            // instead.
                            note_refit_topology_refusal(&src_entry.geom_keys, &geom_keys);
                            RefitPlan::None
                        } else {
                            let uf = src_entry.base_flags | PERFORM_UPDATE;
                            let us = src_entry.update_scratch;
                            if pb.dest_va == pb.source_va && Arc::strong_count(src_entry) == 1 {
                                let a = src_entry.clone();
                                RefitPlan::Ready(a.clone(), a, uf, us)
                            } else if let Some(dst_entry) = map.get(&pb.dest_va)
                                && dst_entry.kind == AsKind::Blas
                                && dst_entry.gpu_va != src_entry.gpu_va
                                && dst_entry.size >= src_entry.size
                                && dst_entry.allow_update == src_entry.allow_update
                                && dst_entry.base_flags == src_entry.base_flags
                                && dst_entry.update_scratch == src_entry.update_scratch
                                && dst_entry.geom_keys == src_entry.geom_keys
                                && Arc::strong_count(dst_entry) == 1
                            {
                                RefitPlan::Ready(src_entry.clone(), dst_entry.clone(), uf, us)
                            } else {
                                RefitPlan::AllocDest(src_entry.clone())
                            }
                        }
                    } else {
                        RefitPlan::None
                    }
                };
                match plan {
                    RefitPlan::Ready(src_as, dest_as, uf, us) => Some((src_as, dest_as, uf, us)),
                    RefitPlan::AllocDest(src_as) => self
                        .alloc_or_reuse_as(
                            pb.dest_va,
                            AsKind::Blas,
                            src_as.size,
                            src_as.allow_update,
                            src_as.base_flags,
                            src_as.update_scratch,
                            src_as.geom_keys.clone(),
                            src_as.num_descs,
                            true,
                        )
                        .map(|dest_as| {
                            let uf = src_as.base_flags | PERFORM_UPDATE;
                            let us = src_as.update_scratch;
                            (src_as, dest_as, uf, us)
                        }),
                    RefitPlan::None => None,
                }
            } else {
                None
            };

            let (ready_flags, dest_as, src_as, source_gpu_va, scratch_need, is_refit) =
                if let Some((src_as, dest_as, update_flags, update_scratch)) = refit_match {
                    let src_va = src_as.gpu_va;
                    (
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(update_flags),
                        dest_as,
                        Some(src_as),
                        src_va,
                        update_scratch,
                        true,
                    )
                } else {
                    let build_flags =
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(cur_base_flags);
                    let allow_update = (cur_base_flags & ALLOW_UPDATE) != 0;
                    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                        Flags: build_flags,
                        NumDescs: host_geoms.len() as u32,
                        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                            pGeometryDescs: host_geoms.as_ptr(),
                        },
                    };
                    let mut info =
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
                    // SAFETY: valid inputs and out pointer.
                    unsafe {
                        self.device5
                            .GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info)
                    };
                    let update_scratch = if allow_update {
                        info.UpdateScratchDataSizeInBytes
                    } else {
                        0
                    };
                    let Some(dest_as) = self.alloc_or_reuse_as(
                        pb.dest_va,
                        AsKind::Blas,
                        info.ResultDataMaxSizeInBytes,
                        allow_update,
                        cur_base_flags,
                        update_scratch,
                        geom_keys,
                        host_geoms.len() as u32,
                        false,
                    ) else {
                        continue;
                    };
                    (
                        build_flags,
                        dest_as,
                        None,
                        0,
                        info.ScratchDataSizeInBytes,
                        false,
                    )
                };

            // What this build leaves the reuse key at `dest_va` as, applied
            // as the list is submitted ([`Self::emit_blas_wave`]): the
            // structure is this build's only once its commands have been
            // sent. A key installed here would let another list's identical
            // request skip a build that may submit after that list — or
            // never, when the title resets the recording.
            // (`LVINUX_AS_DEMOTE` keys every BLAS build, not only the
            // updatable ones: the stamps are the proof a demote rebuild reads
            // what the build read, and a build that leaves no updatable
            // structure must clear the key of the one it replaced — the
            // demote's own rebuild included, or the stale key would name an
            // address that no longer holds an updatable BLAS and spend the
            // frame's demote budget on it every frame.)
            let key_wanted = skip_unchanged_blas() || demote_on();
            let lru_key = if key_wanted {
                match key {
                    Some(key) => LruKey::Set(key),
                    None => LruKey::Clear,
                }
            } else {
                LruKey::Off
            };

            let need_aligned = scratch_need.max(256).next_multiple_of(256);
            let dest_gpu = dest_as.gpu_va;
            let hazard = wave.iter().any(|w| {
                w.dest_as.gpu_va == dest_gpu
                    || (source_gpu_va != 0 && w.dest_as.gpu_va == source_gpu_va)
                    || (w.source_gpu_va != 0 && w.source_gpu_va == dest_gpu)
            });
            if !wave.is_empty() && (hazard || wave_scratch + need_aligned > MAX_WAVE_SCRATCH) {
                self.emit_blas_wave(list, list4, &mut wave, wave_scratch);
                wave_scratch = 0;
            }
            let scratch_off = wave_scratch;
            wave_scratch += need_aligned;
            wave.push(ReadyBlas {
                dest_va: pb.dest_va,
                was_update_req: pb.was_update_req,
                is_refit,
                flags: ready_flags,
                title_flags: pb.title_flags,
                geoms: host_geoms,
                dest_as,
                src_as,
                source_gpu_va,
                scratch_off,
                postbuild: pb.postbuild,
                // A refit updates a source in place: it is not this
                // material's build and must never be kept as one.
                rehydrate: if is_refit { None } else { pb.rehydrate },
                lru_key,
            });
        }
        self.emit_blas_wave(list, list4, &mut wave, wave_scratch);
    }

    /// What a BLAS request costs ([`Budget`]): a refit only when its source
    /// can be refitted.
    fn job_of(&self, b: &OwnedBuild) -> BlasJob {
        if b.is_rehydrate {
            return BlasJob::Rehydrate;
        }
        let update = b.flags & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32 != 0;
        if update && b.source_va != 0 && blas_refit_enabled() {
            let map = self.as_map.read().unwrap_or_else(|e| e.into_inner());
            if map.get(&b.source_va).is_some_and(|e| e.kind == AsKind::Blas && e.allow_update) {
                return BlasJob::Refit;
            }
        }
        BlasJob::Build
    }

    /// Whether the demote `check` may still run: the lookup table still holds
    /// the key its build recorded and no request or naming has moved its
    /// last use (the caller holds `self.queue`, so no request can be recorded
    /// between this and the rebuild), the map still holds a built updatable
    /// BLAS at the address, and every input copy is at the stamp the key was
    /// taken at. Anything else means the address has been asked for, copied
    /// or built again since the selection, or a title write has landed.
    fn demote_still_exact(&self, check: &DemoteCheck) -> bool {
        let dest = check.key.request.dest_va;
        let selected = {
            let lru = self.lru.lock().unwrap_or_else(|e| e.into_inner());
            let current = lru.built.get(&dest).map(|key| (key, lru.last.get(&dest).copied().unwrap_or(0)));
            demote_unchanged(&check.key, check.last, current)
        };
        if !selected {
            return false;
        }
        let live = {
            let map = self.as_map.read().unwrap_or_else(|e| e.into_inner());
            map.get(&dest).is_some_and(|entry| {
                entry.kind == AsKind::Blas && entry.allow_update && entry.built.load(Ordering::Acquire)
            })
        };
        live && unchanged_stamps(&check.key.stamps, stamps_of(&check.key.ranges))
    }

    /// The BLAS requests `new` (in the title's order) within the frame's
    /// budget, after those waiting from earlier frames (oldest first); the
    /// rest waits ([`Backlog`]), its instances masked in the TLAS meanwhile.
    /// A request with postbuild info is never deferred (the title reads it).
    /// Given in chunks, each behind a DRED marker naming its counts.
    fn blas_work(&self, list: &HostList, bound: &mut bool, new: Vec<OwnedBuild>) {
        let mut go: Vec<(OwnedBuild, BlasJob, u64, Option<DemoteCheck>)> = Vec::new();
        let frame = crate::frame::current();
        let moved = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            let BlasQueue { budget, waiting, demotes } = &mut *q;
            let mut moved = false;
            if let Some((given, deferred)) = budget.roll(frame) {
                BUDGET[6].fetch_max(u64::from(given), Ordering::Relaxed);
                BUDGET[7].fetch_max(u64::from(deferred), Ordering::Relaxed);
                if !waiting.is_empty() {
                    BUDGET[3].fetch_add(1, Ordering::Relaxed);
                }
                // Once a frame (#3706): the evicted BLASes an instance named
                // wait for their build again, behind those waiting; then,
                // past the BLAS budget, the least recently named go.
                let wanted = self.lru.lock().unwrap_or_else(|e| e.into_inner()).take_wanted();
                for (key, recipe) in wanted {
                    LRU[3].fetch_add(1, Ordering::Relaxed);
                    let (job, bytes) = (self.job_of(&recipe), input_bytes(&recipe));
                    let new = waiting.push(key, recipe, job, bytes);
                    if !new {
                        // A newer request in the demote's place, not it.
                        demotes.remove(&key);
                    }
                    moved |= new;
                }
                // Idle updatable structures are built again in full without
                // `ALLOW_UPDATE` ([`demote_on`]): the update reservation is
                // what holds the oversized buffer. A rebuild is issued only
                // where the address still holds a built updatable BLAS and
                // the last build's input stamps are unchanged now, so the
                // rebuild reads exactly the bytes that build read
                // ([`BlasKey`], [`stamps_of`]). The same proof is repeated
                // under the queue lock at execution, because the title can
                // record a newer request for the address before this
                // selection is given ([`DemoteCheck`],
                // [`HwRtManager::execute_demotes`]).
                if demote_on() {
                    let mut skip: std::collections::HashSet<u64> = waiting.keys().collect();
                    skip.extend(new.iter().filter(|b| b.dest_va != 0 && !b.is_tlas).map(|b| b.dest_va));
                    let candidates = self
                        .lru
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .demote_candidates(frame, demote_frames(), DEMOTE_BYTES, &skip);
                    let mut demoted = Vec::new();
                    for (key, last, built) in candidates {
                        let live = {
                            let map = self.as_map.read().unwrap_or_else(|e| e.into_inner());
                            map.get(&key).is_some_and(|entry| {
                                entry.kind == AsKind::Blas
                                    && entry.allow_update
                                    && entry.built.load(Ordering::Acquire)
                            })
                        };
                        if !live {
                            DEMOTE[2].fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        if !unchanged_stamps(&built.stamps, stamps_of(&built.ranges)) {
                            DEMOTE[3].fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        demoted.push((key, DemoteCheck { last, key: built.clone() }, demoted_recipe(&built.request)));
                    }
                    if !demoted.is_empty() {
                        let mut lru = self.lru.lock().unwrap_or_else(|e| e.into_inner());
                        for (key, _, recipe) in &demoted {
                            // A later eviction rebuilds it non-updatable too,
                            // until the title asks for it again.
                            lru.recipes.insert(*key, recipe.clone());
                        }
                    }
                    for (key, check, recipe) in demoted {
                        let bytes = input_bytes(&recipe);
                        DEMOTE[0].fetch_add(1, Ordering::Relaxed);
                        DEMOTE[1].fetch_add(bytes, Ordering::Relaxed);
                        demotes.insert(key, check);
                        moved |= waiting.push(key, recipe, BlasJob::Build, bytes);
                    }
                }
                let held: std::collections::HashSet<u64> = waiting.keys().collect();
                self.evict_over_budget(frame, &held);
            }
            let mut taken: HashMap<u64, usize> = HashMap::new();
            for (key, b, job) in waiting.take(budget) {
                moved = true;
                taken.insert(key, go.len());
                let bytes = input_bytes(&b);
                // A demote's check travels with it: revalidated under this
                // lock when its chunk is executed ([`Self::execute_demotes`]).
                let check = demotes.remove(&key);
                go.push((b, job, bytes, check));
            }
            {
                let mut lru = self.lru.lock().unwrap_or_else(|e| e.into_inner());
                for b in new.iter().filter(|b| b.dest_va != 0 && !b.is_tlas) {
                    lru.asked(b, frame);
                }
            }
            for b in new {
                if b.dest_va == 0 || b.is_tlas {
                    continue;
                }
                let (job, bytes) = (self.job_of(&b), input_bytes(&b));
                let key = b.dest_va;
                if let Some(&at) = taken.get(&key) {
                    // Taken from the backlog just now: the newer request
                    // in its place, and a demote's check with the old one.
                    go[at] = (b, job, bytes, None);
                    continue;
                }
                if waiting.contains(key) {
                    demotes.remove(&key);
                    if b.postbuild.is_empty() {
                        waiting.push(key, b, job, bytes);
                        continue;
                    }
                    waiting.remove(key);
                    moved = true;
                }
                if !b.postbuild.is_empty() {
                    budget.force(job, bytes);
                    BUDGET[5].fetch_add(1, Ordering::Relaxed);
                    go.push((b, job, bytes, None));
                } else if budget.admit(job, bytes) {
                    go.push((b, job, bytes, None));
                } else {
                    let i = match job {
                        BlasJob::Build => 0,
                        BlasJob::Rehydrate => 1,
                        BlasJob::Refit => 2,
                    };
                    BUDGET[i].fetch_add(1, Ordering::Relaxed);
                    budget.deferred += 1;
                    if content_skip() == ContentSkip::On {
                        // Deferred by the governor's caps (`BUDGET` is the
                        // same count for the default ones).
                        CSKIP[3].fetch_add(1, Ordering::Relaxed);
                    }
                    moved |= waiting.push(key, b, job, bytes);
                }
            }
            BUDGET[8].fetch_max(waiting.len() as u64, Ordering::Relaxed);
            {
                let mut lru = self.lru.lock().unwrap_or_else(|e| e.into_inner());
                if !lru.rebuilding.is_empty() {
                    for (b, ..) in &go {
                        if lru.rebuilding.remove(&b.dest_va) {
                            LRU[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
            moved
        };
        if moved {
            // The remap table masks those waiting, names those built.
            self.as_map_version.fetch_add(1, Ordering::Release);
        }
        if go.is_empty() {
            return;
        }
        let bytes: Vec<u64> = go.iter().map(|g| g.2).collect();
        let parts = chunks(&bytes, CHUNK_BUILDS, CHUNK_BYTES);
        let count = parts.len();
        let mut go = go.into_iter();
        for (k, r) in parts.into_iter().enumerate() {
            let chunk: Vec<(OwnedBuild, BlasJob, u64, Option<DemoteCheck>)> = go.by_ref().take(r.len()).collect();
            BUDGET[4].fetch_add(1, Ordering::Relaxed);
            // A marker before each chunk (diagnostics, `LVINUX_D3D12_DRED=1`):
            // a device removal among the structure builds names it (#3706).
            #[cfg(feature = "diagnostics")]
            {
                let n = |j: BlasJob| chunk.iter().filter(|c| c.1 == j).count();
                let (builds, rehydrates, refits) = (n(BlasJob::Build), n(BlasJob::Rehydrate), n(BlasJob::Refit));
                let mb = chunk.iter().map(|c| c.2).sum::<u64>() as f64 / (1 << 20) as f64;
                let first = chunk.first().map_or(0, |c| c.0.dest_va);
                list.note_op(|| {
                    format!(
                        "hardware RT: BLAS chunk {} of {count}: {builds} builds, {rehydrates} rehydrates, {refits} \
                         refits, {mb:.1} MB inputs, first {first:#x}",
                        k + 1
                    )
                });
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = (k, count);
            // A demote is executed on its own: its proof is revalidated under
            // the queue lock, which the batch holds across the recording
            // ([`Self::execute_demotes`]).
            let mut plain: Vec<OwnedBuild> = Vec::with_capacity(chunk.len());
            let mut demotes: Vec<(OwnedBuild, DemoteCheck)> = Vec::new();
            for (b, _, _, check) in chunk {
                match check {
                    Some(check) => demotes.push((b, check)),
                    None => plain.push(b),
                }
            }
            if !demotes.is_empty() {
                self.execute_demotes(list, bound, &demotes);
            }
            if !plain.is_empty() {
                self.execute_blas_batch(list, bound, &plain);
            }
        }
    }

    /// The demote rebuilds of one chunk, each revalidated just before it is
    /// given ([`Self::demote_still_exact`]): the selection's proof is a frame
    /// old, and a title request for the address — recorded under this same
    /// queue lock — allocates and shows a structure the rebuild would
    /// replace, orphaning the newer build and leaving the address's key
    /// naming a structure it does not hold. `self.queue` is held across the
    /// batch so nothing can be recorded at an address between its recheck and
    /// its allocation; one that no longer holds is abandoned, leaving the
    /// newer structure, its key and its waiting request alone ([`DEMOTE`]
    /// slot 4).
    fn execute_demotes(&self, list: &HostList, bound: &mut bool, demotes: &[(OwnedBuild, DemoteCheck)]) {
        let _queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let mut exact = Vec::with_capacity(demotes.len());
        for (b, check) in demotes {
            if self.demote_still_exact(check) {
                exact.push(b.clone());
            } else {
                DEMOTE[4].fetch_add(1, Ordering::Relaxed);
            }
        }
        if !exact.is_empty() {
            self.execute_blas_batch(list, bound, &exact);
        }
    }

    /// A copy (or compaction) from `src` to `dest`: a build of `src` that
    /// waits is given now, before it; one of `dest` is dropped (the copy
    /// replaces it).
    fn copy_waiting(&self, list: &HostList, bound: &mut bool, dest: u64, src: u64) {
        let (from, check, dropped) = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            let from = q.waiting.remove(src);
            let check = q.demotes.remove(&src);
            if let Some((_, job, bytes)) = &from {
                q.budget.force(*job, *bytes);
                BUDGET[5].fetch_add(1, Ordering::Relaxed);
            }
            let dropped = q.waiting.remove(dest).is_some();
            q.demotes.remove(&dest);
            (from, check, dropped)
        };
        if from.is_some() || dropped {
            self.as_map_version.fetch_add(1, Ordering::Release);
        }
        if let Some((b, _, _)) = from {
            BUDGET[4].fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("hardware RT: BLAS chunk for a copy: 1 waiting build {src:#x} (to {dest:#x})"));
            match check {
                // A demote caught by a copy is revalidated like any other
                // ([`Self::execute_demotes`]): a newer request at the source
                // has moved its last use, and a newer build there its key.
                Some(check) => self.execute_demotes(list, bound, &[(b, check)]),
                None => self.execute_blas_batch(list, bound, std::slice::from_ref(&b)),
            }
        }
    }

    /// Whether the structure at `b.dest_va` is the one an identical request
    /// would build: the same request, and every input copy at the revision it
    /// was read at with nothing new on the title side.
    fn reuse_unchanged(&self, b: &OwnedBuild) -> bool {
        if !skip_unchanged_blas() || !request_keyable(b) {
            return false;
        }
        let (ranges, stamps) = {
            let lru = self.lru.lock().unwrap_or_else(|e| e.into_inner());
            let Some(key) = lru.built.get(&b.dest_va) else {
                return false;
            };
            if !same_request(&key.request, b) {
                return false;
            }
            (key.ranges.clone(), key.stamps.clone())
        };
        unchanged_stamps(&stamps, stamps_of(&ranges))
    }

    /// `LVINUX_HW_RT_REHYDRATE_FULL`: the kept structure this rehydrate's
    /// inputs were already built into, when its material is byte-for-byte the
    /// same now; otherwise the keyed material to keep once the build is
    /// submitted. Counters say what was keyed and why not.
    fn rehydrate_attempt(&self, list: &HostList, b: &OwnedBuild) -> RehydrateAttempt {
        let keyed = match rehydrate_material(b) {
            Ok(keyed) => {
                RH[RH_KEYED].fetch_add(1, Ordering::Relaxed);
                RH[RH_READ_BYTES].fetch_add(keyed.material.len() as u64, Ordering::Relaxed);
                keyed
            }
            Err(reason) => {
                RH[RH_UNKEYED + reason.index()].fetch_add(1, Ordering::Relaxed);
                return RehydrateAttempt::Unkeyed;
            }
        };
        let found = {
            let mut cache = rehydrate_cache();
            cache.as_mut().map_or(RehydrateLook::Miss, |c| c.look(&keyed.hash, &keyed.material))
        };
        match found {
            // A build of a list not submitted yet is not the structure its
            // bytes would build: the address may be reused in place (its
            // contents are the previous build's until the list is submitted).
            RehydrateLook::Hit(kept) if kept.built.load(Ordering::Acquire) => {
                self.rehydrate_serve(list, b, &kept);
                RehydrateAttempt::Served
            }
            RehydrateLook::Hit(_) => {
                RH[RH_UNSENT].fetch_add(1, Ordering::Relaxed);
                RehydrateAttempt::Keyed(keyed)
            }
            RehydrateLook::OtherInputs => {
                RH[RH_MISMATCH].fetch_add(1, Ordering::Relaxed);
                RehydrateAttempt::Keyed(keyed)
            }
            RehydrateLook::Miss => {
                RH[RH_MISS].fetch_add(1, Ordering::Relaxed);
                RehydrateAttempt::Keyed(keyed)
            }
        }
    }

    /// Maps the kept structure at the rehydrate's destination, as a copy of
    /// the title's would (`execute_copy`'s alias): the same buffer at the new
    /// console address, no card work.
    fn rehydrate_serve(&self, list: &HostList, b: &OwnedBuild, kept: &Arc<HostAs>) {
        // Aliased: the map now holds the same Arc at two console addresses
        // and the cache a third, and `may_reuse_in_place` rebuilds a BLAS in
        // place only while no holder beyond the map keeps it — so a build at
        // either address allocates a fresh buffer while the alias lives.
        // `copied` mirrors `execute_copy`'s convention (a TLAS's reuse rule
        // reads it; a BLAS's guard is the Arc count).
        kept.copied.store(true, Ordering::Release);
        let mut replaced_mirror = None;
        let (previous, previous_tlas) = {
            let mut map = self.as_map.write().unwrap_or_else(|e| e.into_inner());
            let previous = map.insert(b.dest_va, kept.clone());
            let previous_tlas = previous.as_ref().is_some_and(|old| old.kind == AsKind::Tlas);
            if previous_tlas {
                // A previous top level at the address: its mirror slot goes,
                // retired past the fences that may read it.
                let mut tlas = self.tlas_map.write().unwrap_or_else(|e| e.into_inner());
                replaced_mirror = mirror_remove(&mut tlas, b.dest_va);
            }
            (previous, previous_tlas)
        };
        if let Some(old) = replaced_mirror {
            retire_resource(old.buffer);
        }
        // The address held a top level: the shader-visible heaps' slots that
        // name its console VA still point at its buffer, and the heap's kept
        // clone pins it past the map's replacement. Re-point them at the
        // structure that lives at the address now, as `execute_copy` does
        // when it aliases a top level ([`crate::descriptor::refresh_tlas_views`]),
        // so the retired buffer is let go rather than held until the title
        // rewrites the slot.
        if previous_tlas {
            crate::descriptor::refresh_tlas_views(b.dest_va, kept.gpu_va, &kept.buffer);
        }
        // The replaced entry goes outside `as_map`'s lock (`HostAs::Drop`
        // stages a buffer back into the pool).
        drop(previous);
        list.keep(&kept.buffer);
        self.show(list, vec![(b.dest_va, kept.shown())]);
        self.as_map_version.fetch_add(1, Ordering::Release);
        // The structure at the destination is this one, not a build's of its
        // own: a request key left there must not reuse it (`Lru::copied`'s
        // first act).
        self.lru.lock().unwrap_or_else(|e| e.into_inner()).built.remove(&b.dest_va);
        RH[RH_HITS].fetch_add(1, Ordering::Relaxed);
        RH[RH_HIT_BYTES].fetch_add(kept.size, Ordering::Relaxed);
    }

    /// `bound`: set when it bound a pipeline of its own (the sanitising
    /// copies; the title's is set again before its next dispatch).
    fn execute_blas_batch(&self, list: &HostList, bound: &mut bool, builds: &[OwnedBuild]) {
        let _span = crate::timeline::span("hwrt: BLAS batch");
        let Ok(list4) = list.list.cast::<ID3D12GraphicsCommandList4>() else {
            return;
        };
        let started = std::time::Instant::now();
        let mut stage: Vec<u8> = Vec::new();
        // Regions of `stage` decoded from title memory as the list is
        // submitted (`LVINUX_HW_RT_LATE_READ`).
        let mut late: Vec<LateFill> = Vec::new();
        let mut work = Work::default();
        let mut prepared: Vec<PreparedBlas<'_>> = Vec::with_capacity(builds.len().min(64));
        // Destinations this call already gave a structure to: a later request
        // for one must run in order, not reuse the key an earlier one left.
        let mut touched: std::collections::HashSet<u64> = std::collections::HashSet::new();

        for b in builds {
            if b.dest_va == 0 || b.is_tlas {
                continue;
            }
            if !touched.contains(&b.dest_va) && self.reuse_unchanged(b) {
                STATS[16].fetch_add(1, Ordering::Relaxed);
                BUDGET[10].fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // `LVINUX_HW_RT_REHYDRATE_FULL`: a rehydrate whose inputs the
            // layer has already built from takes that structure at its new
            // address, byte-verified, instead of a build on the card.
            let mut rehydrate: Option<RehydrateKeyed> = None;
            if b.is_rehydrate && rehydrate_full() && !touched.contains(&b.dest_va) {
                match self.rehydrate_attempt(list, b) {
                    RehydrateAttempt::Served => {
                        // A later request for this address must run in
                        // order, not look the cache up again.
                        touched.insert(b.dest_va);
                        continue;
                    }
                    RehydrateAttempt::Keyed(keyed) => rehydrate = Some(keyed),
                    RehydrateAttempt::Unkeyed => {}
                }
            }
            // A geometry the build gives inactive is not the build the key
            // was taken of: such a structure is kept neither as a reuse key
            // nor as a rehydrate ([`build_key`]).
            let mut all_given = true;
            // Collect what this build reads only when it can be keyed
            // (`LVINUX_SKIP_UNCHANGED_BLAS=1`); the old path pushes nothing.
            // `LVINUX_AS_DEMOTE` needs the reuse key of every updatable
            // build even with `LVINUX_SKIP_UNCHANGED_BLAS` off: the stamps
            // are how a later demote proves its rebuild reads the bytes this
            // build read.
            let demote_key = demote_on() && b.flags & (ALLOW_UPDATE_BIT | PERFORM_UPDATE_BIT) != 0;
            let mut keyed = (skip_unchanged_blas() || demote_key) && request_keyable(b);
            let mut ranges: Vec<(u64, u64)> = Vec::new();
            let want_compaction = b.postbuild.iter().any(|&(_, kind)| kind == 0);
            let mut flags = pc_build_flags_at(false, b.flags, want_compaction);
            let was_update_req = (flags.0 as u32
                & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32)
                != 0;
            // Clear PERFORM_UPDATE during geometry preparation; `flush_blas_batch`
            // re-enables it only when DXR 1.1 flag/topology parity is verified.
            flags.0 &= !D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0;

            let mut host_geoms: Vec<D3D12_RAYTRACING_GEOMETRY_DESC> =
                Vec::with_capacity(b.geometries.len());
            let mut topology: Vec<u64> = Vec::with_capacity(b.geometries.len());
            let mut index_vas: Vec<u64> = Vec::with_capacity(b.geometries.len());
            let mut late_stamps: Vec<(usize, u64, Arc<AtomicU64>)> = Vec::new();
            let mut refit_safe = true;
            let mut patches: Vec<(usize, u8)> = Vec::new();

            // Every geometry of the title's keeps its place (`GeometryIndex`):
            // one that cannot be given is given inactive.
            for g in &b.geometries {
                let gi = host_geoms.len();
                match *g {
                    OwnedGeometry::Triangles { flags: gflags, index_buffer, .. } => {
                        index_vas.push(index_buffer);
                        match self.prepare_triangles(
                            list,
                            &list4,
                            bound,
                            b,
                            g,
                            &mut stage,
                            &mut late,
                            &mut work,
                            was_update_req,
                            &mut keyed,
                            &mut ranges,
                        ) {
                            Some(PreparedTriangles { desc, staged, content, late_stamp, refit_safe: safe }) => {
                                for (bit, kind) in [(1u8, 1u8), (2, 2), (4, 3)] {
                                    if staged & bit != 0 {
                                        patches.push((gi, kind));
                                    }
                                }
                                // SAFETY: a `TRIANGLES` descriptor of ours.
                                let indexed = unsafe { desc.Anonymous.Triangles.IndexCount } != 0;
                                host_geoms.push(desc);
                                // A meshlet buffer the title wrote anew at the
                                // same address is another topology: built
                                // again, not refitted ([`refit_topology`]).
                                topology.push(refit_topology(indexed, index_buffer, content));
                                if let Some(slot) = late_stamp {
                                    // The stamp arrives with the fill at
                                    // submission: patched into `topology` in
                                    // `flush_blas_waves`.
                                    late_stamps.push((gi, index_buffer, slot));
                                }
                                refit_safe &= safe;
                            }
                            None => {
                                all_given = false;
                                host_geoms.push(self.inactive_geometry(true, gflags));
                                topology.push(0);
                            }
                        }
                    }
                    OwnedGeometry::Aabbs { flags: gflags, count, start_address, stride } => {
                        let desc = self
                            .prepare_aabbs(list, gflags, count, start_address, stride, &mut keyed, &mut ranges)
                            .unwrap_or_else(|| {
                                all_given = false;
                                self.inactive_geometry(false, gflags)
                            });
                        host_geoms.push(desc);
                        topology.push(0);
                        index_vas.push(0);
                    }
                }
            }

            // The material was read before the geometry above was decoded
            // from the same title bytes. Read it again and keep the build
            // only when the material is still the key's: a write between the
            // key's read and the decode built a structure from bytes the key
            // does not describe, and a later request for the key's bytes must
            // not be served it. A write after a span's copy is harmless: the
            // copy is already taken, and if the bytes are written back before
            // this read the match is honest. The window this cannot see is
            // per span: a write that lands after the key read the span but
            // before (or during) its copy for the build, and is written back
            // before this read of it. That copy can then hold the interim
            // bytes while this read matches the key, and the structure is
            // kept under a key one span does not describe (the alternative,
            // deriving the key from the decode's own copies, is a decode
            // signature this path does not take).
            if all_given && let Some(keyed) = rehydrate.take() {
                let again = rehydrate_material_bytes(b);
                if let Ok(now) = &again {
                    RH[RH_READ_BYTES].fetch_add(now.len() as u64, Ordering::Relaxed);
                }
                match again {
                    Ok(now) if material_same(&now, &keyed.material) => rehydrate = Some(keyed),
                    // Changed between the key and the decode (or not
                    // re-readable now): keep nothing.
                    _ => {
                        RH[RH_CHANGED].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }

            if !host_geoms.is_empty() {
                touched.insert(b.dest_va);
                prepared.push(PreparedBlas {
                    dest_va: b.dest_va,
                    source_va: b.source_va,
                    was_update_req,
                    flags,
                    title_flags: b.flags,
                    geoms: host_geoms,
                    topology,
                    index_vas,
                    late_stamps,
                    refit_safe,
                    patches,
                    postbuild: &b.postbuild,
                    key: build_key(keyed, all_given, b, &ranges),
                    rehydrate: if all_given { rehydrate } else { None },
                });
                // Cap per-chunk staging buffer at 16 MiB so large initial rehydrate
                // batches stay friendly to upload-chunk pooling.
                if stage.len() >= (16 << 20) {
                    self.flush_blas_batch(list, &list4, &mut stage, &mut late, &mut prepared, &mut work);
                }
            }
        }
        self.flush_blas_batch(list, &list4, &mut stage, &mut late, &mut prepared, &mut work);
        STATS[12].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    /// A procedural geometry as the build is given it, `None` if it cannot be.
    #[allow(clippy::too_many_arguments)]
    fn prepare_aabbs(
        &self,
        list: &HostList,
        gflags: u32,
        count: u64,
        start_address: u64,
        stride: u64,
        keyed: &mut bool,
        ranges: &mut Vec<(u64, u64)>,
    ) -> Option<D3D12_RAYTRACING_GEOMETRY_DESC> {
        if start_address == 0 || count == 0 || stride < 24 {
            return None;
        }
        let bytes = count.saturating_mul(stride);
        let sh = crate::shadow::find(start_address, bytes)?;
        sh.refresh(list, start_address, bytes);
        list.keep(&sh.buffer);
        let host_aabb = sh.gpu(start_address);
        if host_aabb == 0 || !host_aabb.is_multiple_of(8) {
            return None;
        }
        if *keyed {
            ranges.push((start_address, bytes));
        }
        Some(D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(gflags as i32),
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                AABBs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                    AABBCount: count,
                    AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: host_aabb,
                        StrideInBytes: stride,
                    },
                },
            },
        })
    }

    /// A triangle geometry as the build is given it ([`PreparedTriangles`]);
    /// `None` if it cannot be given. Indices are in range of the vertex
    /// count given and positions sane whatever the title's buffers hold:
    /// decoded on the CPU with [`sane_triangle`] / [`sane_position`], else
    /// copied on the card (`clamp_ib`, `copy_vb`) at every build and refit.
    #[allow(clippy::too_many_arguments)]
    fn prepare_triangles(
        &self,
        list: &HostList,
        list4: &ID3D12GraphicsCommandList4,
        bound: &mut bool,
        b: &OwnedBuild,
        g: &OwnedGeometry,
        stage: &mut Vec<u8>,
        late: &mut Vec<LateFill>,
        work: &mut Work,
        was_update_req: bool,
        keyed: &mut bool,
        ranges: &mut Vec<(u64, u64)>,
    ) -> Option<PreparedTriangles> {
        let OwnedGeometry::Triangles {
            flags: gflags,
            transform3x4,
            index_format,
            vertex_format,
            index_count,
            vertex_count,
            index_buffer,
            vertex_buffer,
            vertex_stride,
        } = *g
        else {
            return None;
        };
        if vertex_buffer == 0 || vertex_count == 0 {
            return None;
        }
        let mut staged = 0u8;
        // Of a meshlet index buffer, the stamp of the bytes decoded
        // ([`meshlet_check`]; 0 otherwise): part of the topology a refit
        // must find the same ([`refit_topology`]).
        let mut content = 0u64;
        // The stamp of a late meshlet decode, which only arrives when the
        // list is submitted ([`LateFill`]).
        let mut late_stamp: Option<Arc<AtomicU64>> = None;
        // Whether this geometry's topology is known well enough for a refit
        // of its source to read it: false forces a build.
        let mut refit_safe = true;
        // Bit 15 of StrideInBytes is title's winding-flip flag
        // for meshlet index buffers (`LoadTriangles`: `s14 >> 15`).
        let flip_winding = (vertex_stride & 0x8000) != 0;
        let actual_stride = vertex_stride & 0x7FFF;

        // The decodes below read raw title memory, which a submission the
        // title made earlier may still hold work that writes. With
        // `LVINUX_HW_RT_DRAIN` the wait comes first, so what they read is as
        // of the last executed submission. Nothing of this module's is locked
        // here (`execute_blas_batch` takes its tables only around them).
        if drain_wanted() && reads_title_content(vertex_format, index_format, index_buffer) {
            drain_submitted_work();
        }

        // Where the vertices come from: decoded into `stage` (sane already),
        // or the title's buffer on the card.
        let (mut vfmt, mut host_vb, mut vstride, vb_staged) = if vertex_format == TITLE_QUANT24_VFMT {
            if late_read() {
                // Structural only: the count the title gave. The header's
                // bias, scale and swizzle and the vertices are read as the
                // list is submitted (`LateFill`), so a rebuild cannot bake
                // bytes from before the submissions that wrote them.
                let (vb_off, fill) =
                    stage_quant24_late(stage, vertex_buffer, vertex_count, actual_stride)?;
                late.push(fill);
                staged |= 1;
                // Decoded from title memory: no shadow copy of the source is keyed.
                *keyed = false;
                (DXGI_FORMAT_R32G32B32_FLOAT, vb_off, 12u64, true)
            } else {
                let Some((vb_off, bias, scale, swizzle, first_pos, extrema)) =
                    decode_title_quant24_vb(vertex_buffer, vertex_count, actual_stride, stage)
                else {
                    static BAD_Q24: AtomicU64 = AtomicU64::new(0);
                    if BAD_Q24.fetch_add(1, Ordering::Relaxed) < 16 {
                        tracing::warn!(
                            rehydrate = b.is_rehydrate,
                            dest = format_args!("{:#x}", b.dest_va),
                            vb = format_args!("{vertex_buffer:#x}"),
                            vertex_count,
                            actual_stride,
                            "hwrt: failed to decode the title's quant24 VB; geometry given inactive"
                        );
                    }
                    return None;
                };
                STATS[15].fetch_add(u64::from(vertex_count) * 12, Ordering::Relaxed);
                note_decoded(vertex_buffer, extrema);
                let qn = STATS[8].fetch_add(1, Ordering::Relaxed);
                if qn < 6 {
                    tracing::debug!(
                        idx = qn,
                        rehydrate = b.is_rehydrate,
                        dest = format_args!("{:#x}", b.dest_va),
                        vcount = vertex_count,
                        swizzle,
                        bias = ?bias,
                        scale = ?scale,
                        v0 = ?first_pos,
                        "hwrt: decoded the title's quant24 3D vertex buffer"
                    );
                }
                staged |= 1;
                // Decoded from title memory: no shadow copy of the source is keyed.
                *keyed = false;
                (DXGI_FORMAT_R32G32B32_FLOAT, vb_off, 12u64, true)
            }
        } else {
            let vfmt = pc_vertex_format(vertex_format);
            let Some(valign) = dxr_vertex_align(vfmt) else {
                static BAD_FMT: AtomicU64 = AtomicU64::new(0);
                if BAD_FMT.fetch_add(1, Ordering::Relaxed) < 16 {
                    tracing::warn!(
                        console_fmt = vertex_format,
                        pc_fmt = vfmt.0,
                        rehydrate = b.is_rehydrate,
                        "hwrt: unsupported BLAS vertex format; geometry given inactive"
                    );
                }
                return None;
            };
            let fmt_sz = format_bytes(vfmt);
            let vstride = if actual_stride != 0 { actual_stride } else { fmt_sz };
            let vbytes = u64::from(vertex_count.saturating_sub(1))
                .saturating_mul(vstride)
                .saturating_add(fmt_sz.max(vstride))
                .max(16);
            let sh = crate::shadow::find(vertex_buffer, vbytes)?;
            sh.refresh(list, vertex_buffer, vbytes);
            list.keep(&sh.buffer);
            let host_vb = sh.gpu(vertex_buffer);
            if host_vb == 0 || !host_vb.is_multiple_of(valign) || !vstride.is_multiple_of(valign) {
                return None;
            }
            if *keyed {
                ranges.push((vertex_buffer, vbytes));
            }
            (vfmt, host_vb, vstride, false)
        };

        let (host_ib, icount, ifmt_eff, vcount_eff) = if index_format == TITLE_MESHLET_IFMT {
            if index_buffer == 0 || index_count < 3 {
                return None;
            }
            // Decoded on the CPU: triangles out of range are `0,0,0`
            // ([`sane_triangle`]).
            let decoded = if late_read() {
                // Structural only: the count the title gave. The header
                // words, packed triangles and vertex indices are read as the
                // list is submitted (`LateFill`); the triangles past the
                // buffer's packed count keep their reserved `0,0,0`. The
                // per-mesh cache is bypassed: its key is the address alone,
                // so it could not tell a rewritten buffer from the one it
                // decoded. The fill stamps what it decodes at submission and
                // the caller patches it into the topology; no stamp forces a
                // build ([`late_topology`]).
                let (off, fill) = stage_meshlet_late(
                    stage,
                    index_buffer,
                    index_count,
                    vertex_count,
                    flip_winding,
                    meshlet_check(),
                )?;
                late_stamp = fill.stamp.clone();
                if late_stamp.is_some() {
                    // The topology's content is unknown until the fill runs.
                    refit_safe = false;
                }
                late.push(fill);
                staged |= 2;
                Some((off, (index_count / 3) * 3))
            } else if !b.is_rehydrate {
                // Dynamic/skinned BLASes rebuild every frame with the same
                // immutable meshlet IB: cache the decoded buffer once.
                self.cached_meshlet_ib(list, index_buffer, index_count, vertex_count, flip_winding).map(
                    |(ib, n, stamp)| {
                        content = stamp;
                        if meshlet_check() && stamp == 0 {
                            refit_safe = false;
                        }
                        (ib, n)
                    },
                )
            } else {
                // Static rehydrated BLASes are built once: pack into the
                // shared batch upload chunk without allocating per-mesh buffers.
                // A stamp is only needed of a structure a later refit may read.
                let updatable = was_update_req
                    || (b.flags
                        & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32)
                        != 0;
                let need_stamp = meshlet_check() && updatable;
                decode_title_meshlet_ib(
                    index_buffer,
                    index_count,
                    vertex_count,
                    flip_winding,
                    need_stamp,
                    stage,
                )
                .map(|(off, n, _, stamp)| {
                    content = stamp;
                    if need_stamp && stamp == 0 {
                        refit_safe = false;
                    }
                    STATS[9].fetch_add(1, Ordering::Relaxed);
                    STATS[15].fetch_add(u64::from(n) * 2, Ordering::Relaxed);
                    staged |= 2;
                    (off, n)
                })
            };
            let Some((ib, decoded_icount)) = decoded else {
                static BAD_MIB: AtomicU64 = AtomicU64::new(0);
                if BAD_MIB.fetch_add(1, Ordering::Relaxed) < 16 {
                    tracing::warn!(
                        rehydrate = b.is_rehydrate,
                        dest = format_args!("{:#x}", b.dest_va),
                        ib = format_args!("{index_buffer:#x}"),
                        index_count,
                        vertex_count,
                        "hwrt: failed to decode title meshlet IB; geometry given inactive"
                    );
                }
                return None;
            };
            // Decoded from title memory (or a GPU cache of it): not keyed.
            *keyed = false;
            (ib, decoded_icount, DXGI_FORMAT_R16_UINT, vertex_count)
        } else {
            let ifmt = pc_index_format(index_format);
            if index_count > 0 || (index_buffer != 0 && ifmt != DXGI_FORMAT_UNKNOWN) {
                if index_buffer == 0
                    || index_count < 3
                    || !matches!(ifmt, DXGI_FORMAT_R16_UINT | DXGI_FORMAT_R32_UINT)
                {
                    return None;
                }
                let icount = (index_count / 3) * 3;
                let isize = if ifmt == DXGI_FORMAT_R16_UINT { 2u64 } else { 4u64 };
                let ibytes = u64::from(icount).saturating_mul(isize).max(4);
                let sh = crate::shadow::find(index_buffer, ibytes)?;
                sh.refresh(list, index_buffer, ibytes);
                list.keep(&sh.buffer);
                let host_ib = sh.gpu(index_buffer);
                if host_ib == 0 || !host_ib.is_multiple_of(isize) {
                    return None;
                }
                if *keyed {
                    ranges.push((index_buffer, ibytes));
                }
                let mut eff_vc = vertex_count;
                // Shared terrain/patch pools sometimes pass a sub-patch
                // `vertex_count` smaller than `max_idx + 1`: widen the vertex
                // count when the same shadow buffer covers it. What the CPU
                // reads is a hint only (a buffer it cannot read, or one the
                // card writes, may hold other indices): the indices the build
                // reads are clamped on the card against the count given.
                let ib_key = (index_buffer, icount, ifmt.0);
                let cached_max = if was_update_req {
                    self.validated_ibs.read().unwrap_or_else(|e| e.into_inner()).get(&ib_key).copied()
                } else {
                    None
                };
                let scanned_max = if late_read() {
                    // `LVINUX_HW_RT_LATE_READ`: the scan reads buffer
                    // contents at translation, and its answer (`eff_vc`) is
                    // baked into the build's `VertexCount` and the clamp
                    // dispatch recorded now, so it cannot move to submission
                    // without restructuring the build planner. The title's
                    // `vertex_count` stands; triangles past it degenerate, as
                    // before the hint widened anything.
                    None
                } else if let Some(m) = cached_max {
                    Some(m)
                } else if let Some(m) = max_index(index_buffer, ibytes, icount, ifmt == DXGI_FORMAT_R16_UINT) {
                    if !b.is_rehydrate {
                        self.validated_ibs.write().unwrap_or_else(|e| e.into_inner()).insert(ib_key, m);
                    }
                    Some(m)
                } else {
                    None
                };
                if let Some(max_idx) = scanned_max
                    && max_idx >= vertex_count
                {
                    let exp_vc = max_idx.saturating_add(1);
                    let exp_bytes = u64::from(max_idx)
                        .saturating_mul(vstride)
                        .saturating_add(format_bytes(vfmt).max(vstride));
                    if !vb_staged
                        && let Some(sh_exp) = crate::shadow::find(vertex_buffer, exp_bytes)
                        && sh_exp.gpu(vertex_buffer) == host_vb
                    {
                        sh_exp.refresh(list, vertex_buffer, exp_bytes);
                        list.keep(&sh_exp.buffer);
                        if *keyed {
                            // The widened part is read too, from the same copy.
                            ranges.push((vertex_buffer, exp_bytes));
                        }
                        eff_vc = exp_vc;
                        SANITY[6].fetch_add(1, Ordering::Relaxed);
                    } else {
                        // Before, the whole geometry was left out (and those
                        // after it took its `GeometryIndex`): now only its
                        // triangles past the vertex count degenerate.
                        SANITY[3].fetch_add(1, Ordering::Relaxed);
                        static OOB_IB: AtomicU64 = AtomicU64::new(0);
                        if OOB_IB.fetch_add(1, Ordering::Relaxed) < 16 {
                            tracing::warn!(
                                rehydrate = b.is_rehydrate,
                                dest = format_args!("{:#x}", b.dest_va),
                                console_ifmt = index_format,
                                vertex_count,
                                icount,
                                max_idx,
                                "hwrt: BLAS index past the vertex count; those triangles degenerate"
                            );
                        }
                    }
                }
                // The build's indices: the title's copied on the card, each
                // triangle naming a vertex at or past `eff_vc` made `0,0,0`.
                let tris = icount / 3;
                if tris > SANITIZE_MOST {
                    return None;
                }
                let dst = self.work(list, work, u64::from(tris) * 12)?;
                #[cfg(feature = "diagnostics")]
                list.note_op(|| format!("hardware RT: index clamp, {tris} triangles, {eff_vc} vertices"));
                self.sanitize(list4, work, 1, &self.clamp_ib_pso, host_ib, dst, tris, eff_vc, u32::from(isize == 4));
                *bound = true;
                SANITY[0].fetch_add(1, Ordering::Relaxed);
                (dst, icount, DXGI_FORMAT_R32_UINT, eff_vc)
            } else {
                let vc = (vertex_count / 3) * 3;
                if vc < 3 {
                    return None;
                }
                (0, 0, DXGI_FORMAT_UNKNOWN, vc)
            }
        };

        // Float positions from the title's buffer: copied on the card with
        // those not finite or farther than 1e10 made NaN (an inactive
        // triangle). Packed formats cannot hold such values.
        if !vb_staged && matches!(vfmt, DXGI_FORMAT_R32G32B32_FLOAT | DXGI_FORMAT_R32G32_FLOAT) {
            if vcount_eff > SANITIZE_MOST {
                return None;
            }
            let dst = self.work(list, work, u64::from(vcount_eff) * 12)?;
            let components = if vfmt == DXGI_FORMAT_R32G32B32_FLOAT { 3 } else { 2 };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("hardware RT: vertex copy, {vcount_eff} vertices"));
            self.sanitize(list4, work, 2, &self.copy_vb_pso, host_vb, dst, vcount_eff, vstride as u32, components);
            *bound = true;
            SANITY[1].fetch_add(1, Ordering::Relaxed);
            (vfmt, host_vb, vstride) = (DXGI_FORMAT_R32G32B32_FLOAT, dst, 12);
        }

        let host_tx = if transform3x4 != 0 {
            if let Some(sh) = crate::shadow::find(transform3x4, 48) {
                sh.refresh(list, transform3x4, 48);
                list.keep(&sh.buffer);
                if *keyed {
                    ranges.push((transform3x4, 48));
                }
                let tx = sh.gpu(transform3x4);
                let read = if tx.is_multiple_of(16) {
                    Some(tx)
                } else if let Some(tx_bytes) = transform_bytes(transform3x4) {
                    let tx_off = align_stage(stage);
                    stage.extend_from_slice(&tx_bytes);
                    staged |= 4;
                    Some(tx_off)
                } else {
                    None
                };
                if let Some(tx) = transform_out(read, tx_missing_out()) {
                    // Unreadable with the switch off: the identity, as
                    // before, built at the origin of its BLAS instead of
                    // where the title put it.
                    tx
                } else {
                    SANITY[7].fetch_add(1, Ordering::Relaxed);
                    return None;
                }
            } else if let Some(tx) = transform_out(None, tx_missing_out()) {
                tx
            } else {
                SANITY[7].fetch_add(1, Ordering::Relaxed);
                return None;
            }
        } else {
            0
        };

        Some(PreparedTriangles {
            desc: D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(gflags as i32),
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: host_tx,
                        IndexFormat: ifmt_eff,
                        VertexFormat: vfmt,
                        IndexCount: icount,
                        VertexCount: vcount_eff,
                        IndexBuffer: host_ib,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: host_vb,
                            StrideInBytes: vstride,
                        },
                    },
                },
            },
            staged,
            content,
            late_stamp,
            refit_safe,
        })
    }

    /// `bound`: set when it bound a pipeline of its own (the title's are set
    /// again before its next dispatch, `crate::list::external`).
    fn execute_build(&self, list: &HostList, bound: &mut bool, b: &OwnedBuild) {
        if !b.is_tlas {
            self.execute_blas_batch(list, bound, std::slice::from_ref(b));
            return;
        }
        let _span = crate::timeline::span("hwrt: TLAS build");
        let Ok(list4) = list.list.cast::<ID3D12GraphicsCommandList4>() else {
            return;
        };
        if b.dest_va == 0 {
            return;
        }
        let started = std::time::Instant::now();
        let want_compaction = b.postbuild.iter().any(|&(_, kind)| kind == 0);
        let mut flags = pc_build_flags_at(true, b.flags, want_compaction);
        let uav_barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            ..Default::default()
        };
        {
            // --- TLAS BUILD ---
            // Always perform full TLAS rebuild (fast on RT cores, avoids stale
            // instance-count / source-mismatch hazards).
            flags.0 &= !D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0;
            let allow_update =
                (flags.0 & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0) != 0;

            let n = b.num_descs;
            // `LVINUX_HW_RT_CONTENT_SKIP`: a build whose recorded content and
            // BLAS table are provably unchanged leaves the structure in place;
            // `report` makes the decision, counts it and builds anyway.
            // Nothing with a postbuild answer owed is skipped (the title reads
            // it).
            let skip_mode = content_skip();
            let mut sig_stamps: Option<Vec<u64>> = None;
            let mut sig_version = 0u64;
            if skip_mode != ContentSkip::Off && b.postbuild.is_empty() && n > 0 && b.instance_descs_va != 0 {
                let ibytes = u64::from(n) * 64;
                sig_stamps = stamps_of(&[(b.instance_descs_va, ibytes)]);
                sig_version = self.as_map_version.load(Ordering::Acquire);
                let (decision, kept) = {
                    let mirror = self.tlas_map.read().unwrap_or_else(|e| e.into_inner());
                    let decision = match mirror_find(&mirror, b.dest_va) {
                        Some(at) => tlas_skip_decision(
                            skip_mode,
                            mirror[at].2.sig.as_ref(),
                            mirror[at].1,
                            n,
                            flags.0 as u32,
                            sig_version,
                            sig_stamps.as_deref(),
                        ),
                        None => TlasSkipDecision::NoPriorBuild,
                    };
                    // Cloned out of the lock: `keep` takes the list's own
                    // lock, which a submitting thread holds while it takes
                    // this one (`at_submit`'s signature install).
                    let kept = if skip_applies(skip_mode, decision) {
                        mirror_find(&mirror, b.dest_va).map(|at| mirror[at].2.buffer.clone())
                    } else {
                        None
                    };
                    (decision, kept)
                };
                if let Some(buffer) = kept {
                    list.keep(&buffer);
                    CSKIP[0].fetch_add(1, Ordering::Relaxed);
                    // The structure stays, so no remap table is uploaded and
                    // no feedback marks come back for the BLASes its
                    // instances name. Under the budget ([`BlasLru::victims`])
                    // those would age out past `keep` frames though every
                    // frame still traces them. Name them again at this frame,
                    // as a completed pass does ([`Feedback::drop`] →
                    // [`BlasLru::complete`]): the table the kept top level was
                    // last built from is what its instances resolve through,
                    // and its keys are recorded on both of its shapes — with
                    // or without a sample ([`BlasRefs::keys`]).
                    let entry = {
                        let map = self.as_map.read().unwrap_or_else(|e| e.into_inner());
                        map.get(&b.dest_va).cloned()
                    };
                    // The refs lock is taken alone, as the table fill does
                    // ([`Feedback::drop`] holds it while it takes `lru`).
                    let refs =
                        entry.and_then(|entry| entry.refs.lock().unwrap_or_else(|e| e.into_inner()).clone());
                    if let Some(refs) = refs {
                        let frame = crate::frame::current();
                        let mut lru = self.lru.lock().unwrap_or_else(|e| e.into_inner());
                        name_kept_top_level(&mut lru, frame, &refs);
                    }
                    return;
                }
                match decision {
                    // Would have been skipped: `report`'s count.
                    TlasSkipDecision::Skip => {
                        CSKIP[1].fetch_add(1, Ordering::Relaxed);
                    }
                    TlasSkipDecision::Disabled => {}
                    _ => {
                        CSKIP[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            let mut host_inst_va = 0u64;
            let mut dst_inst_used: Option<ID3D12Resource> = None;
            if n > 0 && b.instance_descs_va != 0 {
                let ibytes = u64::from(n) * 64;
                let Some(src_shadow) = crate::shadow::find(b.instance_descs_va, ibytes) else {
                    tracing::warn!(
                        va = format_args!("{:#x}", b.instance_descs_va),
                        n,
                        "hwrt: TLAS InstanceDescs shadow not found"
                    );
                    return;
                };
                src_shadow.refresh(list, b.instance_descs_va, ibytes);
                list.keep(&src_shadow.buffer);
                let src_gpu = src_shadow.gpu(b.instance_descs_va);
                let src_bias = (src_gpu & 15) as u32;
                let src_aligned = src_gpu & !15;

                // Instances of this build's own: another list's remap, or
                // another execution of this one in flight, never writes them.
                let Some((dst_inst_buf, _)) = self.lease(list, ibytes) else {
                    return;
                };
                // Snapshot-at-submit hash table of all currently live BLAS mappings!
                // Rebuilt in cached CPU RAM only when `as_map_version` changes and
                // sequentially copied into the upload chunk (zero WC memory reads).
                let frame_now = crate::frame::current();
                let want_feedback =
                    feedback_always() || samples_feedback(frame_now, feedback_stride_on());
                // On the frames without feedback (`LVINUX_HW_RT_FEEDBACK_STRIDE=1`:
                // three of four) the table leaves out `queue.waiting` and
                // `lru.evicted` (their `[c_va, 0]` dummies): fewer slots, a
                // shorter upload on most builds (ReTerry v0.9.0 `6161d06`).
                let approx_blas = if want_feedback {
                    self.queue.lock().unwrap_or_else(|e| e.into_inner()).waiting.len()
                        + self.lru.lock().unwrap_or_else(|e| e.into_inner()).evicted.len()
                        + self.as_map.read().unwrap_or_else(|e| e.into_inner()).len()
                } else {
                    self.as_map.read().unwrap_or_else(|e| e.into_inner()).len()
                };
                let cap = ((approx_blas + 1024) * 2).next_power_of_two().max(4096) as u32;
                let table_bytes = u64::from(cap) * 16;
                let tlas_va = b.dest_va;
                // The marks of the BLASes its instances name (#3706): a
                // word per slot, copied back, read when the list is reset.
                // Sampled every `FEEDBACK_FRAME_STRIDE` frames when
                // `LVINUX_HW_RT_FEEDBACK_STRIDE=1` (30 times inside the
                // 120-frame keep window): 75% of the leases, readback copies
                // and CPU scans are gone; unset, every build samples.
                let feedback_res: Option<(ID3D12Resource, u64, ID3D12Resource, u64)> =
                    if want_feedback {
                        let Some((used_buf, used_va)) = self.lease(list, u64::from(cap) * 4) else {
                            return;
                        };
                        let Some((readback, rb_bucket)) = self.readback(u64::from(cap) * 4) else {
                            return;
                        };
                        Some((used_buf, used_va, readback, rb_bucket))
                    } else {
                        None
                    };
                let given: Arc<Mutex<Option<Arc<BlasRefs>>>> = Arc::new(Mutex::new(None));
                let given_fill = given.clone();
                let Some(table_buf) = list.plane_upload(table_bytes, (0, 0), move |dst_ptr| {
                    let Some(mgr) = manager() else { return };
                    let t0 = std::time::Instant::now();
                    let refs = mgr.fill_blas_table(cap, want_feedback, dst_ptr as *mut [u64; 2]);
                    *given_fill.lock().unwrap_or_else(|e| e.into_inner()) = Some(refs.clone());
                    // The TLAS keeps the BLASes the table names until its
                    // next build (those its builds in flight name are
                    // retired, past them).
                    let tlas = {
                        let map = mgr.as_map.read().unwrap_or_else(|e| e.into_inner());
                        map.get(&tlas_va).filter(|e| e.kind == AsKind::Tlas).cloned()
                    };
                    let old = match &tlas {
                        Some(tlas) => tlas.refs.lock().unwrap_or_else(|e| e.into_inner()).replace(refs),
                        None => Some(refs),
                    };
                    drop(tlas);
                    if let Some(old) = old {
                        retire(old);
                    }
                    STATS[13].fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
                }) else {
                    // No table, so no `Feedback` is made to return the
                    // readback lease with it (`Feedback::drop` is its only
                    // other way back): give it to the pool here, as a pass
                    // that came back with no marks would, rather than lose
                    // the buffer and its VRAM from the lease accounting.
                    if let Some((_, _, readback, rb_bucket)) = feedback_res {
                        let let_go = self
                            .readbacks
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .give(rb_bucket, readback, LEASE_SPARE, lease_now_ms(), lease_idle_ms());
                        for over in let_go {
                            retire_resource(over);
                        }
                    }
                    return;
                };
                list.keep(&table_buf);

                let stats_buf = {
                    let pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                    list.keep(&pool.stats);
                    pool.stats.clone()
                };

                // The mark this build's remap writes into `g_used`; 0 when not
                // sampling (the shader writes none then, and the stats buffer
                // stands in as a valid, never-written dummy UAV).
                let (stamp, used_uav_va) =
                    if let Some((_, used_va, readback, rb_bucket)) = &feedback_res {
                        let stamp = self.lru.lock().unwrap_or_else(|e| e.into_inner()).submit(frame_now);
                        list.keep(readback);
                        list.hold(Box::new(Feedback {
                            stamp,
                            cap,
                            readback: Some(readback.clone()),
                            bucket: *rb_bucket,
                            table: given.clone(),
                        }));
                        (stamp, *used_va)
                    } else {
                        // SAFETY: live buffer kept on the list; `stamp == 0`
                        // means `REMAP_HLSL` never writes it.
                        (0, unsafe { stats_buf.GetGPUVirtualAddress() })
                    };

                // Run GPU instance-VA remapping compute shader right before TLAS build.
                // Only record `g_stats` atomics on periodic log frames (1 of 600).
                let next_tlas = STATS[2].load(Ordering::Relaxed) + 1;
                let record_stats = u32::from(next_tlas <= 5 || next_tlas.is_multiple_of(600));
                let params: [u32; 5] = [n, cap - 1, src_bias, stamp, record_stats];
                #[cfg(feature = "diagnostics")]
                list.note_op(|| format!("hardware RT: instance remap, {n} instances (table {cap})"));
                let inst_to_read = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                            pResource: unsafe { std::mem::transmute_copy(&dst_inst_buf) },
                            Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                            StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            StateAfter: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        }),
                    },
                };
                // SAFETY: open list, live buffers kept on list, the title's binding is set again after it (`bound`).
                unsafe {
                    list4.ResourceBarrier(std::slice::from_ref(&uav_barrier));
                    list4.SetComputeRootSignature(&self.remap_root);
                    list4.SetPipelineState(if fast_remap(stamp) {
                        &self.remap_fast_pso
                    } else {
                        &self.remap_pso
                    });
                    list4.SetComputeRoot32BitConstants(0, 5, params.as_ptr().cast(), 0);
                    list4.SetComputeRootShaderResourceView(1, src_aligned);
                    list4.SetComputeRootShaderResourceView(2, table_buf.GetGPUVirtualAddress());
                    list4.SetComputeRootUnorderedAccessView(3, dst_inst_buf.GetGPUVirtualAddress());
                    list4.SetComputeRootUnorderedAccessView(4, stats_buf.GetGPUVirtualAddress());
                    list4.SetComputeRootUnorderedAccessView(5, used_uav_va);
                    list4.Dispatch(n.div_ceil(64), 1, 1);
                    match &feedback_res {
                        Some((used_buf, _, readback, _)) => {
                            list4.ResourceBarrier(&[
                                inst_to_read,
                                crate::host::transition(
                                    used_buf,
                                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                                ),
                            ]);
                            list4.CopyBufferRegion(readback, 0, used_buf, 0, u64::from(cap) * 4);
                            list4.ResourceBarrier(&[crate::host::transition(
                                used_buf,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            )]);
                        }
                        None => {
                            list4.ResourceBarrier(std::slice::from_ref(&inst_to_read));
                        }
                    }
                    host_inst_va = dst_inst_buf.GetGPUVirtualAddress();
                }
                *bound = true;
                dst_inst_used = Some(dst_inst_buf);
            }

            let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
                Flags: flags,
                NumDescs: if host_inst_va != 0 { n } else { 0 },
                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                    InstanceDescs: host_inst_va,
                },
            };
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            // SAFETY: valid inputs and out pointer.
            unsafe { self.device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
            let Some((_, scratch_va)) = self.lease(list, info.ScratchDataSizeInBytes) else {
                return;
            };
            let Some(dest_as) = self.alloc_or_reuse_as(
                b.dest_va,
                AsKind::Tlas,
                info.ResultDataMaxSizeInBytes,
                allow_update,
                flags.0,
                0,
                Vec::new(),
                inputs.NumDescs,
                false,
            ) else {
                return;
            };
            list.keep(&dest_as.buffer);
            // The build this list records: a copy later in it may alias the
            // buffer, its commands run first ([`copy_may_alias`]); from the
            // list's submission a copy may alias it in another list too
            // ([`HostAs::built`]).
            note_build_recorded(list, &dest_as);
            {
                let built = dest_as.built.clone();
                list.at_submit(move || built.store(true, Ordering::Release));
            }

            // SAFETY: open list, live resources kept on list.
            unsafe {
                list4.BuildRaytracingAccelerationStructure(
                    &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: dest_as.gpu_va,
                        Inputs: inputs,
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: scratch_va,
                    },
                    None,
                );
                if let Some(ref dst_inst_buf) = dst_inst_used {
                    let inst_to_uav = D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            Transition: std::mem::ManuallyDrop::new(
                                D3D12_RESOURCE_TRANSITION_BARRIER {
                                    pResource: std::mem::transmute_copy(dst_inst_buf),
                                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                    StateBefore: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                                    StateAfter: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                },
                            ),
                        },
                    };
                    list4.ResourceBarrier(&[uav_barrier, inst_to_uav]);
                } else {
                    list4.ResourceBarrier(&[uav_barrier]);
                }
            }
            self.emit_postbuild_batch(
                list,
                &list4,
                &[(dest_as.gpu_va, info.ResultDataMaxSizeInBytes, b.postbuild.as_slice())],
            );
            // What this build read, installed as the list is submitted: a
            // build recorded into a list the title resets without submitting
            // must never make a later build skip a structure no build
            // produced. (`sig_stamps` is `None` with the switch off or a
            // postbuild owed, and the install is skipped then.)
            if let Some(stamps) = sig_stamps.take() {
                let sig = Mutex::new(Some(TlasSig {
                    gpu_va: dest_as.gpu_va,
                    count: n,
                    flags: flags.0 as u32,
                    version: sig_version,
                    stamps,
                }));
                let console_va = b.dest_va;
                list.at_submit(move || {
                    // `at_submit` wants an `Fn`: the signature is taken, so a
                    // second run (which no path makes) installs nothing.
                    let Some(sig) = sig.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                        return;
                    };
                    let Some(mgr) = manager() else { return };
                    let mut tlas = mgr.tlas_map.write().unwrap_or_else(|e| e.into_inner());
                    if let Some(at) = mirror_find(&tlas, console_va)
                        && tlas[at].1 == sig.gpu_va
                    {
                        tlas[at].2.sig = Some(sig);
                    }
                });
            }
            STATS[13].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            rt_built(true, b.flags, b.flags & PERFORM_UPDATE_BIT != 0);
            let tlas_n = STATS[2].fetch_add(1, Ordering::Relaxed) + 1;
            // The card's counts are copied back at every TLAS build (32
            // bytes): the 5 s line reads its instances masked for a BLAS
            // not built yet (`report_line`).
            {
                let (remap_matched, remap_missed, first_missed_blas) = {
                    let pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some((ref rb, ptr)) = pool.stats_rb {
                        // Zero-stall read of the previously completed snapshot,
                        // then queue a fresh GPU copy of `pool.stats` for the next log.
                        // SAFETY: persistently mapped 256-byte readback buffer.
                        let words = unsafe { std::slice::from_raw_parts(ptr, 4) };
                        let matched = words[0];
                        let missed = words[1];
                        let miss_va = u64::from(words[2]) | (u64::from(words[3]) << 32);
                        list.keep(&pool.stats);
                        list.keep(rb);
                        let to_src = D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                Transition: std::mem::ManuallyDrop::new(
                                    D3D12_RESOURCE_TRANSITION_BARRIER {
                                        pResource: unsafe { std::mem::transmute_copy(&pool.stats) },
                                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                                    },
                                ),
                            },
                        };
                        let to_uav = D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                Transition: std::mem::ManuallyDrop::new(
                                    D3D12_RESOURCE_TRANSITION_BARRIER {
                                        pResource: unsafe { std::mem::transmute_copy(&pool.stats) },
                                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                                        StateAfter: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                    },
                                ),
                            },
                        };
                        // SAFETY: open list, buffers kept on list.
                        unsafe {
                            list4.ResourceBarrier(&[to_src]);
                            list4.CopyBufferRegion(rb, 0, &pool.stats, 0, 32);
                            list4.ResourceBarrier(&[to_uav]);
                        }
                        (matched, missed, miss_va)
                    } else {
                        (0, 0, 0)
                    }
                };
                if !(tlas_n <= 5 || tlas_n.is_multiple_of(600)) {
                    return;
                }
                let live = self.as_map.read().unwrap_or_else(|e| e.into_inner()).len();
                tracing::info!(
                    tlas_builds = tlas_n,
                    blas_builds = STATS[0].load(Ordering::Relaxed),
                    blas_refits = STATS[1].load(Ordering::Relaxed),
                    blas_update_fb = STATS[10].load(Ordering::Relaxed),
                    blas_waves = STATS[11].load(Ordering::Relaxed),
                    blas_prep_ms = STATS[12].load(Ordering::Relaxed) / 1000,
                    tlas_prep_ms = STATS[13].load(Ordering::Relaxed) / 1000,
                    rehydrates = STATS[3].load(Ordering::Relaxed),
                    copies = STATS[4].load(Ordering::Relaxed),
                    freed_with_title_memory = STATS[5].load(Ordering::Relaxed),
                    tlas_hits = STATS[6].load(Ordering::Relaxed),
                    tlas_misses = STATS[7].load(Ordering::Relaxed),
                    q24_vbs = STATS[8].load(Ordering::Relaxed),
                    meshlet_ibs = STATS[9].load(Ordering::Relaxed),
                    remap_matched,
                    remap_missed,
                    first_missed_blas = format_args!("{first_missed_blas:#x}"),
                    live_as = live,
                    instances = inputs.NumDescs,
                    dest_va = format_args!("{:#x}", b.dest_va),
                    "hwrt: built native DXR TLAS"
                );
            }
        }
    }

    /// Batches postbuild info queries across one or more acceleration structures
    /// at disjoint 16-byte offsets inside `pool.postbuild` so an entire BLAS
    /// wave pays only one `UAV -> COPY_SOURCE` and one `COPY_SOURCE -> UAV`
    /// barrier instead of `2N` barriers.
    ///
    /// Items are `(structure, size told at prebuild, (destination, info type) pairs)`.
    fn emit_postbuild_batch(
        &self,
        list: &HostList,
        list4: &ID3D12GraphicsCommandList4,
        items: &[(u64, u64, &[(u64, u32)])],
    ) {
        struct Entry {
            as_gpu_va: u64,
            pc_type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_TYPE,
            bytes: u64,
            dest_va: u64,
            sh: Arc<crate::shadow::Shadow>,
        }
        let mut entries: Vec<Entry> = Vec::new();
        for &(as_gpu_va, told, descs) in items {
            for &(dest_va, info_type) in descs {
                if dest_va == 0 {
                    continue;
                }
                let (pc_type, bytes) = match postbuild_answer(info_type, told) {
                    PostbuildAnswer::Skip => continue,
                    PostbuildAnswer::Size(size) => {
                        let Some(sh) = crate::shadow::find(dest_va, 8) else {
                            continue;
                        };
                        sh.refresh(list, dest_va, 8);
                        sh.gpu_writes(list, dest_va, 8);
                        list.keep(&sh.buffer);
                        // SAFETY: live buffer.
                        let at = unsafe { sh.buffer.GetGPUVirtualAddress() } + sh.offset(dest_va);
                        let words = [(0u64, size as u32), (4, (size >> 32) as u32)].map(|(k, v)| {
                            D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at + k, Value: v }
                        });
                        // SAFETY: open list; the shadow buffer is written by
                        // copies here as below (common state, promoted).
                        unsafe { list4.WriteBufferImmediate(2, words.as_ptr(), None) };
                        #[cfg(feature = "diagnostics")]
                        crate::dxr::note_answer("hardware", if info_type == 0 { "compacted" } else { "current" }, None, [size, 0, 0]);
                        continue;
                    }
                    PostbuildAnswer::Host(t, bytes) => (t, bytes),
                };
                let Some(sh) = crate::shadow::find(dest_va, bytes) else {
                    continue;
                };
                sh.refresh(list, dest_va, bytes);
                sh.gpu_writes(list, dest_va, bytes);
                list.keep(&sh.buffer);
                entries.push(Entry { as_gpu_va, pc_type, bytes, dest_va, sh });
            }
        }
        if entries.is_empty() {
            return;
        }
        let pb_buf = {
            let pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            list.keep(&pool.postbuild);
            pool.postbuild.clone()
        };
        // SAFETY: live resource kept on `list`.
        let pb_base = unsafe { pb_buf.GetGPUVirtualAddress() };
        const SLOTS: usize = 65536 / 16;
        let to_src = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: non-owning borrow inside `ManuallyDrop`; `pb_buf` outlives the barrier call.
                    pResource: unsafe { std::mem::transmute_copy(&pb_buf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        let to_uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: non-owning borrow inside `ManuallyDrop`; `pb_buf` outlives the barrier call.
                    pResource: unsafe { std::mem::transmute_copy(&pb_buf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    StateAfter: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                }),
            },
        };
        for chunk in entries.chunks(SLOTS) {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("hardware RT: postbuild info, {} entries", chunk.len()));
            let keys: Vec<(i32, u64)> = chunk.iter().map(|e| (e.pc_type.0, e.bytes)).collect();
            // SAFETY: open list, live buffers kept on list; disjoint 16-byte
            // slots inside `pb_buf`.
            unsafe {
                for run in size_query_runs(&keys, batch_size_queries()) {
                    let sources: Vec<u64> =
                        chunk[run.first..run.first + run.len].iter().map(|e| e.as_gpu_va).collect();
                    let pb_desc = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                        DestBuffer: pb_base + run.offset(0),
                        InfoType: chunk[run.first].pc_type,
                    };
                    list4.EmitRaytracingAccelerationStructurePostbuildInfo(&pb_desc, &sources);
                }
                list4.ResourceBarrier(std::slice::from_ref(&to_src));
                for (slot, e) in chunk.iter().enumerate() {
                    list4.CopyBufferRegion(
                        &e.sh.buffer,
                        e.sh.offset(e.dest_va),
                        &pb_buf,
                        (slot as u64) * 16,
                        e.bytes,
                    );
                }
                list4.ResourceBarrier(std::slice::from_ref(&to_uav));
            }
        }
    }

    /// `CopyRaytracingAccelerationStructure`: CLONE and COMPACT, whose
    /// destination is functionally the source structure, become the same host
    /// structure under the destination address (the host has no smaller
    /// compacted layout to offer, and the title never reads compacted bytes).
    /// VISUALIZE, SERIALIZE and DESERIALIZE give the destination a different
    /// layout: aliasing a structure into them would hand the title the wrong
    /// bytes, so those copies are skipped and logged, not aliased. A source
    /// the host never saw (no build or rehydrate mapped it) has no structure
    /// to alias: the copy is dropped, counted and logged
    /// ([`note_copy_unseen`]), as one whose build may run later is.
    fn execute_copy(&self, list: &HostList, dest: u64, src: u64, mode: u32) {
        if dest == 0 || src == 0 || dest == src {
            return;
        }
        if !copy_aliases(mode) {
            warn_copy_skipped(mode);
            return;
        }
        let mut is_blas = false;
        let mut refreshed = None;
        let mut replaced_mirror = None;
        // The entry a copy replaces at `dest`, dropped past the map guard: a
        // TLAS's `Drop` stages its buffer into the AS pool, so it is let go
        // outside the lock, as `alloc_or_reuse_as` does (taken by the insert
        // at `hwrt.rs:6321-6322`, retired past it at `hwrt.rs:6340-6342`).
        let mut replaced = None;
        {
            let mut map = self.as_map.write().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&src).cloned() {
                // Only a source whose build will have run by the time the
                // destination's readers do may be aliased: one submitted
                // ([`HostAs::built`]), or one recorded earlier in this very
                // list, whose commands run first ([`build_in_recording`]).
                // A build recorded into another list that may be submitted
                // after this one ([`refit_sources_built`]'s hazard,
                // `hwrt.rs:277-296`) would hand `dest`'s readers a buffer no
                // submitted build produced: the copy is skipped, counted and
                // logged, and the destination keeps what it held.
                let built = existing.built.load(Ordering::Acquire);
                let recorded = build_in_recording(
                    existing.build_in.load(Ordering::Acquire),
                    &existing.build_token,
                    std::ptr::from_ref(list) as usize,
                    |key| list.first_use(key),
                );
                if !copy_may_alias(built, recorded) {
                    note_copy_refused(dest, src);
                    return;
                }
                is_blas = existing.kind == AsKind::Blas;
                // Aliased: `may_reuse_in_place` refuses to rebuild this buffer
                // under either address's readers, so a future build/update at
                // `src` or `dest` allocates a fresh buffer (`Arc::strong_count`
                // alone would let a second worker's transient Arc defeat the
                // reuse of a TLAS; Darner `353404b`).
                existing.copied.store(true, Ordering::Release);
                if is_blas {
                    self.show_copy(list, dest, src);
                }
                // A TLAS that was at `dest` keeps its last reference until the
                // heap slots that name it are pointed at the new structure:
                // dropping it first would leave them naming a freed buffer.
                let previous = map.insert(dest, existing.clone());
                let previous_tlas = previous.as_ref().is_some_and(|old| old.kind == AsKind::Tlas);
                // The alias is a top level at `dest` now ([`TlasSlot`]), its
                // signature empty, so the first build there is no skip; a
                // previous top level's mirror slot goes, retired below.
                if existing.kind == AsKind::Tlas {
                    let slot = TlasSlot { buffer: existing.buffer.clone(), sig: None };
                    let mut tlas = self.tlas_map.write().unwrap_or_else(|e| e.into_inner());
                    replaced_mirror = mirror_put(&mut tlas, dest, existing.gpu_va, slot);
                    drop(tlas);
                    refreshed = Some((existing.gpu_va, existing.buffer.clone(), previous));
                } else {
                    if previous_tlas {
                        let mut tlas = self.tlas_map.write().unwrap_or_else(|e| e.into_inner());
                        replaced_mirror = mirror_remove(&mut tlas, dest);
                    }
                    replaced = previous;
                }
                STATS[4].fetch_add(1, Ordering::Relaxed);
            } else {
                note_copy_unseen(dest, src);
            }
        }
        // Past the guard: a replaced TLAS stages its buffer into the AS pool
        // in `Drop` (`hwrt.rs:6308-6310`), never under `as_map`, as
        // `alloc_or_reuse_as` retires its replaced entry past the guard
        // (`hwrt.rs:6340-6342`).
        drop(replaced);
        if let Some(old) = replaced_mirror {
            retire_resource(old.buffer);
        }
        if let Some((gpu_va, buffer, previous)) = refreshed {
            crate::descriptor::refresh_tlas_views(dest, gpu_va, &buffer);
            drop(previous);
        }
        if is_blas {
            self.as_map_version.fetch_add(1, Ordering::Release);
            self.lru.lock().unwrap_or_else(|e| e.into_inner()).copied(dest, src, crate::frame::current());
        }
    }
}

/// The copy modes whose destination is the source structure itself: CLONE
/// (0) and COMPACT (1). COMPACT's host size is not reported back through
/// postbuild info, so the alias is the same structure at the source's size.
fn copy_aliases(mode: u32) -> bool {
    matches!(mode, 0 | 1)
}

/// Whether the `n`th skipped copy of a kind is logged: the first eight, then
/// every power of two — the cadence the refit and clamp warnings use — so a
/// title that copies every frame cannot fill the log.
const fn copy_skip_logged(n: u64) -> bool {
    n <= 8 || n.is_power_of_two()
}

/// Copies skipped because their source's build was neither submitted nor
/// recorded into the copying list ([`copy_may_alias`]): the destination keeps
/// whatever it held rather than naming a structure no submitted build
/// produced. Printed on the `hardware RT` report line.
static COPY_REFUSED: AtomicU64 = AtomicU64::new(0);

/// Counts a copy skipped for an unbuilt source, logging the first eight and
/// then every power of two (as [`source_built`] does for refits).
fn note_copy_refused(dest: u64, src: u64) {
    let n = COPY_REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if copy_skip_logged(n) {
        tracing::warn!(
            n,
            dest = format_args!("{dest:#x}"),
            src = format_args!("{src:#x}"),
            "hwrt: a copy's source build is in a list that may run after the copy: skipped rather than aliased unbuilt"
        );
    }
}

/// Copies whose source the host never saw (no build or rehydrate mapped the
/// address): there is no structure to alias, so the destination keeps what it
/// held. Printed on the `hardware RT` report line beside [`COPY_REFUSED`].
static COPY_UNSEEN: AtomicU64 = AtomicU64::new(0);

/// Counts a copy skipped because the host never saw its source, logging the
/// first eight and then every power of two (as [`note_copy_refused`] does).
fn note_copy_unseen(dest: u64, src: u64) {
    let n = COPY_UNSEEN.fetch_add(1, Ordering::Relaxed) + 1;
    if copy_skip_logged(n) {
        tracing::warn!(
            n,
            dest = format_args!("{dest:#x}"),
            src = format_args!("{src:#x}"),
            "hwrt: a copy's source has no host structure (never built or rehydrated): skipped"
        );
    }
}

/// The [`COPY_SKIP_WARNED`] place of a copy mode with no host data path
/// (VISUALIZE = 2, SERIALIZE = 3, DESERIALIZE = 4): one per real mode, and
/// one for anything else (a title's garbage), so each warns once and no
/// warning is repeated per copy. CLONE and COMPACT never reach here
/// ([`copy_aliases`]).
fn copy_skip_slot(mode: u32) -> usize {
    match mode {
        2..=4 => mode as usize - 2,
        _ => 3,
    }
}

/// Which copy modes have had their one warning ([`copy_skip_slot`]).
static COPY_SKIP_WARNED: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];

/// Logs the first copy of a mode with no host data path: those destinations
/// have their own layouts, and the copy is skipped rather than filled with a
/// structure. A mode past D3D12's range shares one further warning with the
/// others, so it too is logged once, not per copy.
fn warn_copy_skipped(mode: u32) {
    if !COPY_SKIP_WARNED[copy_skip_slot(mode)].swap(true, Ordering::Relaxed) {
        tracing::warn!(mode, "hardware RT: acceleration-structure copy mode has no host data path; the copy is skipped");
    }
}

/// The first and the longest wait before [`manager`] tries again after a
/// failure that may pass: the first call can come before the host is made
/// (early startup), and a resource failure can be transient. The wait doubles
/// up to the second, so a per-draw lookup ([`tlas_gpu_va`]) does not pay a
/// feature query and a manager build on every draw while there is none.
const MANAGER_RETRY_MS: u64 = 250;
const MANAGER_RETRY_MOST_MS: u64 = 8_000;

/// The manager, made on the first call the host can serve it. A failure that
/// may pass (no host yet, a feature query that failed, a resource failure) is
/// **not** cached for the run:
/// the old `OnceLock<Option<_>>` made a transient absence at the first call
/// indistinguishable from "the card cannot", and `LVINUX_HW_RT=1` then ran
/// the whole session with no structures at all. Success is cached, and so is
/// a card that lacks DXR 1.1: that verdict will not change under this host.
fn manager() -> Option<&'static HwRtManager> {
    static MGR: OnceLock<Option<HwRtManager>> = OnceLock::new();
    if let Some(known) = MGR.get() {
        return known.as_ref();
    }
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static NOT_BEFORE: AtomicU64 = AtomicU64::new(0);
    static WAIT: AtomicU64 = AtomicU64::new(MANAGER_RETRY_MS);
    static ATTEMPT: Mutex<()> = Mutex::new(());
    let start = START.get_or_init(std::time::Instant::now);
    let now = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    // The fast path stays lock-free: while there is no manager, a call before
    // the next attempt is answered from the clock alone.
    if now() < NOT_BEFORE.load(Ordering::Acquire) {
        return None;
    }
    let _one = ATTEMPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(known) = MGR.get() {
        return known.as_ref();
    }
    if now() < NOT_BEFORE.load(Ordering::Acquire) {
        return None;
    }
    // Arrange the next attempt before this one: every path below that leaves
    // the cell empty has then already set the wait, which doubles on failure.
    let wait = WAIT.load(Ordering::Relaxed).max(MANAGER_RETRY_MS);
    NOT_BEFORE.store(now().saturating_add(wait), Ordering::Release);
    WAIT.store(wait.saturating_mul(2).min(MANAGER_RETRY_MOST_MS), Ordering::Relaxed);
    let host = host()?;
    let Some(tier) = queried_tier(&host.device) else {
        // The query itself failed (a removed device, a driver mid-restart):
        // that is not the card's verdict, so it is retried on the backoff
        // set above, like a failed manager build, and never cached.
        static FAILED: AtomicU64 = AtomicU64::new(0);
        let n = FAILED.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::warn!(n, "hwrt: DXR tier query failed (retried)");
        }
        return None;
    };
    if tier.0 < D3D12_RAYTRACING_TIER_1_1.0 || host.device.cast::<ID3D12Device5>().is_err() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                tier = tier.0,
                "LVINUX_HW_RT=1 requested, but host GPU lacks DXR 1.1"
            );
        });
        // A successful query below 1.1, and the interfaces' absence, do not
        // change under this host: the old cache, kept.
        let _ = MGR.set(None);
        return None;
    }
    match HwRtManager::new(&host.device) {
        Ok(mgr) => {
            let _ = MGR.set(Some(mgr));
            MGR.get().and_then(Option::as_ref)
        }
        Err(e) => {
            static FAILED: AtomicU64 = AtomicU64::new(0);
            let n = FAILED.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                // Counted and logged as [`source_built`] logs refits: a
                // failure that repeats must not warn on every call.
                tracing::warn!(n, error = %e, "hwrt: failed to initialize DXR 1.1 manager (retried)");
            }
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Public API for `lvinux-hle` (`XboxBvhBuilder.dll`) and `lvinux-gpu`
// ---------------------------------------------------------------------------

/// `XboxBvhBuilder::GetRaytracingAccelerationStructurePrebuildInfo`.
pub fn prebuild_info(
    inputs: *const XboxBuildInputs,
    _stream_desc: *const u8,
    out: *mut XboxPrebuildInfo,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: checked non-null out pointer.
    let out = unsafe { &mut *out };
    *out = XboxPrebuildInfo {
        result_data_max_size: 256,
        scratch_data_size: 256,
        update_scratch_data_size: 256,
    };
    if inputs.is_null() {
        return;
    }
    let Some(mgr) = manager() else { return };
    // SAFETY: checked non-null inputs.
    let inp = unsafe { inputs.read_unaligned() };
    let mut host_geoms = Vec::new();
    let host_inputs = if inp.kind == 0 {
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: pc_build_flags_at(true, inp.flags, false),
            NumDescs: inp.num_descs,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: 0,
            },
        }
    } else {
        // SAFETY: title passed valid geometry descriptors for `num_descs`.
        let geoms = unsafe { read_geometries(&inp) };
        host_geoms.reserve(geoms.len());
        for g in geoms {
            match g {
                OwnedGeometry::Triangles {
                    flags,
                    transform3x4,
                    index_format,
                    vertex_format,
                    index_count,
                    vertex_count,
                    vertex_stride,
                    ..
                } => {
                    let vfmt = pc_vertex_format(vertex_format);
                    if dxr_vertex_align(vfmt).is_none() || vertex_count == 0 {
                        continue;
                    }
                    let ifmt_raw = pc_index_format(index_format);
                    let (ifmt, icount) = if index_count > 0 {
                        if !matches!(ifmt_raw, DXGI_FORMAT_R16_UINT | DXGI_FORMAT_R32_UINT) {
                            continue;
                        }
                        (ifmt_raw, (index_count / 3) * 3)
                    } else {
                        (DXGI_FORMAT_UNKNOWN, 0)
                    };
                    host_geoms.push(D3D12_RAYTRACING_GEOMETRY_DESC {
                        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                        Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32),
                        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                                // Only non-zero vs zero matters for prebuild sizing.
                                Transform3x4: if transform3x4 != 0 { 16 } else { 0 },
                                IndexFormat: ifmt,
                                VertexFormat: vfmt,
                                IndexCount: icount,
                                VertexCount: vertex_count,
                                IndexBuffer: 0,
                                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                    StartAddress: 0,
                                    StrideInBytes: if vertex_format == TITLE_QUANT24_VFMT {
                                        12
                                    } else {
                                        (vertex_stride & 0x7FFF).max(format_bytes(vfmt))
                                    },
                                },
                            },
                        },
                    });
                }
                OwnedGeometry::Aabbs {
                    flags,
                    count,
                    stride,
                    ..
                } => {
                    if count == 0 || stride < 24 {
                        continue;
                    }
                    host_geoms.push(D3D12_RAYTRACING_GEOMETRY_DESC {
                        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                        Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32),
                        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                            AABBs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                                AABBCount: count,
                                AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                    StartAddress: 0,
                                    StrideInBytes: stride,
                                },
                            },
                        },
                    });
                }
            }
        }
        if host_geoms.is_empty() {
            return;
        }
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: pc_build_flags_at(false, inp.flags, false),
            NumDescs: host_geoms.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: host_geoms.as_ptr(),
            },
        }
    };
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: valid inputs and out pointer.
    unsafe { mgr.device5.GetRaytracingAccelerationStructurePrebuildInfo(&host_inputs, &mut info) };
    // Return aligned sizes; keep title scratch tiny since host manages its own VRAM scratch.
    out.result_data_max_size = told_size(info.ResultDataMaxSizeInBytes);
    out.scratch_data_size = 256;
    out.update_scratch_data_size = 256;
    #[cfg(feature = "diagnostics")]
    crate::dxr::note_answer(
        "hardware",
        "prebuild",
        crate::dxr::shape_key(inputs as u64),
        [out.result_data_max_size, out.scratch_data_size, out.update_scratch_data_size],
    );
}

/// The size the title is told a structure takes: the host's, at least
/// 256 bytes and a multiple of 256 (the structures' address alignment), so
/// what the title places after it stays aligned.
fn told_size(host: u64) -> u64 {
    host.max(256).next_multiple_of(256)
}

/// The most structures one `EmitRaytracingAccelerationStructurePostbuildInfo`
/// call covers (`LVINUX_AS_SIZE_BATCH`; fork `hwrt.rs:4062-4098`).
const SIZE_BATCH: usize = 32;
/// The staging slot one postbuild result occupies in `ScratchPool::postbuild`:
/// 16 bytes, the size of the serialization answer this tree asks the card
/// for and the alignment of its two `UINT64`s.
const SIZE_SLOT: u64 = 16;

/// Whether postbuild queries are batched (`LVINUX_AS_SIZE_BATCH`, on unless
/// `0`).
fn batch_size_queries() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::toggled!("LVINUX_AS_SIZE_BATCH"))
}

/// One `EmitRaytracingAccelerationStructurePostbuildInfo` call: entries
/// `first..first+len` of a chunk, all one info type and output size, whose
/// results fill the staging slots of those entries in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SizeRun {
    first: usize,
    len: usize,
}

impl SizeRun {
    /// The chunk entry its `i`-th result belongs to.
    fn entry(&self, i: usize) -> usize {
        self.first + i
    }

    /// The byte offset of its `i`-th result in the staging buffer.
    fn offset(&self, i: usize) -> u64 {
        self.entry(i) as u64 * SIZE_SLOT
    }
}

/// The runs `entries` are queried in: consecutive entries of one info type
/// whose output fills one staging slot ([`SIZE_SLOT`]), at most
/// [`SIZE_BATCH`] each; with `batch` off, one run an entry (the old path).
/// D3D12 writes a batched call's results as a contiguous array, one output
/// structure per source in order (Microsoft, *EmitRaytracingAccelerationStructurePostbuildInfo*:
/// "a contiguous array of NumSourceAccelerationStructures output structures"),
/// and a run's sources are in entry order, so a result never lands in another
/// structure's slot.
fn size_query_runs(entries: &[(i32, u64)], batch: bool) -> Vec<SizeRun> {
    let mut runs = Vec::new();
    let mut start = 0;
    while start < entries.len() {
        let (info_type, bytes) = entries[start];
        let mut end = start + 1;
        if batch && bytes == SIZE_SLOT {
            while end < entries.len() && end - start < SIZE_BATCH && entries[end] == (info_type, bytes) {
                end += 1;
            }
        }
        runs.push(SizeRun { first: start, len: end - start });
        start = end;
    }
    runs
}

/// How a postbuild-info request of the title is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostbuildAnswer {
    /// Written as a constant (`WriteBufferImmediate`, two dwords): a size.
    Size(u64),
    /// Emitted by the host and copied: this type, this many bytes.
    Host(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_TYPE, u64),
    Skip,
}

/// The compacted and current sizes are the size told at prebuild
/// ([`told_size`]), as the title's own builder path answers them
/// (`LVINUX_BVH_SIZE_ANSWER`, on by default): the title copies the
/// structure into memory of that size and places what follows after it.
/// The host's own numbers are another card's layout, with no promise of
/// being a multiple of 256, and nothing of the title's structure memory is
/// read on this path (the host holds the structures), so only the
/// placement they cause matters (#3706: misaligned views on NVIDIA).
fn postbuild_answer(info_type: u32, told: u64) -> PostbuildAnswer {
    match info_type {
        0 | 3 => PostbuildAnswer::Size(told_size(told)),
        2 => PostbuildAnswer::Host(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_SERIALIZATION, 16),
        _ => PostbuildAnswer::Skip,
    }
}

/// `XboxBvhBuilder::BuildRaytracingAccelerationStructureBatched2X`.
pub fn build_batched2(list: This, num_descs: u32, descs: *const XboxBatchedBuildDesc2) {
    if list.is_null() || descs.is_null() || num_descs == 0 {
        return;
    }
    let n = capped_count(num_descs, descs as u64, size_of::<XboxBatchedBuildDesc2>(), "batched build descriptors");
    let mut builds = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: title passed `num_descs` descriptors (those past the bound
        // are not read, as the sanitising copies do not read past theirs).
        let d = unsafe { descs.add(i).read_unaligned() };
        let is_tlas = d.desc.inputs.kind == 0;
        // SAFETY: valid geometry array when BLAS.
        let geometries = unsafe { read_geometries(&d.desc.inputs) };
        let mut postbuild = Vec::new();
        if d.num_postbuild_info_descs > 0 && !d.postbuild_info_descs.is_null() {
            for j in 0..capped_count(
                d.num_postbuild_info_descs,
                d.postbuild_info_descs as u64,
                size_of::<XboxPostbuildDesc>(),
                "postbuild-info descriptors",
            ) {
                // SAFETY: title passed `num_postbuild_info_descs` descriptors.
                let p = unsafe { d.postbuild_info_descs.add(j).read_unaligned() };
                postbuild.push((p.dest_buffer, p.info_type));
            }
        }
        builds.push(OwnedBuild {
            dest_va: d.desc.dest_va,
            source_va: d.desc.source_va,
            is_tlas,
            is_rehydrate: false,
            flags: d.desc.inputs.flags,
            num_descs: d.desc.inputs.num_descs,
            instance_descs_va: if is_tlas { d.desc.inputs.descs } else { 0 },
            geometries,
            postbuild,
        });
    }
    crate::list::record_hwrt(list, HwRtOp::Build(builds));
}

/// `XboxBvhBuilder::BuildRaytracingAccelerationStructure`.
pub fn build_single(
    list: This,
    desc: *const XboxBuildDesc,
    num_postbuild: u32,
    postbuild: *const XboxPostbuildDesc,
) {
    if list.is_null() || desc.is_null() {
        return;
    }
    // SAFETY: checked non-null.
    let d = unsafe { desc.read_unaligned() };
    let batched = XboxBatchedBuildDesc2 {
        desc: d,
        num_postbuild_info_descs: num_postbuild,
        _pad: 0,
        postbuild_info_descs: postbuild,
        stream_desc: [0, 0],
    };
    build_batched2(list, 1, &batched);
}

/// `XboxBvhBuilder::RehydrateRaytracingAccelerationStructureBatched2X` (and `BatchedX`).
pub fn rehydrate_batched2(
    list: This,
    num_descs: u32,
    descs: *const XboxBuildDesc,
    _src_vas: *const u64,
) -> HRESULT {
    if list.is_null() || (num_descs > 0 && descs.is_null()) {
        return E_INVALIDARG;
    }
    if num_descs == 0 {
        return S_OK;
    }
    let n = capped_count(num_descs, descs as u64, size_of::<XboxBuildDesc>(), "rehydrate descriptors");
    let mut builds = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: title passed `num_descs` descriptors (those past the bound
        // are not read, as the sanitising copies do not read past theirs).
        let d = unsafe { descs.add(i).read_unaligned() };
        // SAFETY: rehydration descriptors contain full `D3D12_RAYTRACING_GEOMETRY_DESC` buffers!
        let geometries = unsafe { read_geometries(&d.inputs) };
        builds.push(OwnedBuild {
            dest_va: d.dest_va,
            source_va: 0,
            is_tlas: false,
            is_rehydrate: true,
            flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32,
            num_descs: d.inputs.num_descs,
            instance_descs_va: 0,
            geometries,
            postbuild: Vec::new(),
        });
    }
    STATS[3].fetch_add(n as u64, Ordering::Relaxed);
    crate::list::record_hwrt(list, HwRtOp::Build(builds));
    S_OK
}

/// `XboxBvhBuilder::CopyRaytracingAccelerationStructure`.
pub fn copy_as(list: This, dest_va: u64, src_va: u64, mode: u32) {
    if list.is_null() || dest_va == 0 || src_va == 0 {
        return;
    }
    crate::list::record_hwrt(
        list,
        HwRtOp::Copy {
            dest: dest_va,
            src: src_va,
            mode,
        },
    );
}

/// Executes a recorded `HwRtOp` on a real `HostList` (now, or in the title
/// list's order with `LVINUX_THIN=1`: `crate::list::external`). Whether it
/// bound a pipeline of its own.
pub(crate) fn execute_op(list: &HostList, op: HwRtOp) -> bool {
    let Some(mgr) = manager() else { return false };
    let mut bound = false;
    let _span = crate::timeline::span("hwrt: an op");
    // In the trail a device loss prints (`crate::host::log_removal_context`):
    // our own work on the card, beside the title's.
    crate::host::trail(|| match &op {
        HwRtOp::Build(builds) => {
            let tlas = builds.iter().filter(|b| b.is_tlas).count();
            let rehydrates = builds.iter().filter(|b| b.is_rehydrate).count();
            format!(
                "hardware RT: {} structure builds recorded ({tlas} TLAS, {rehydrates} rehydrates), list {:#x}",
                builds.len(),
                std::ptr::from_ref(list) as usize
            )
        }
        HwRtOp::Copy { dest, src, mode } => {
            format!("hardware RT: structure copy recorded {src:#x} to {dest:#x} (mode {mode})")
        }
    });
    match op {
        HwRtOp::Build(builds) => {
            // A marker before each piece of our own work on the card
            // (diagnostics, `LVINUX_D3D12_DRED=1`): a device removal among
            // the structure builds names them (#3706: none of the title's
            // commands was among those a removal stopped). BLAS work goes
            // in chunks with markers of their own (`blas_work`).
            let mut run: Vec<OwnedBuild> = Vec::new();
            for b in builds {
                if !b.is_tlas {
                    run.push(b);
                    continue;
                }
                // The BLAS requests before it, and those waiting from
                // earlier frames within the budget, first.
                mgr.blas_work(list, &mut bound, std::mem::take(&mut run));
                #[cfg(feature = "diagnostics")]
                {
                    let (dest, source) = (b.dest_va, b.source_va);
                    list.note_op(|| format!("hardware RT: TLAS build {dest:#x} (from {source:#x}, instance remap first)"));
                }
                mgr.execute_build(list, &mut bound, &b);
            }
            if !run.is_empty() {
                mgr.blas_work(list, &mut bound, run);
            }
        }
        HwRtOp::Copy { dest, src, mode } => {
            mgr.copy_waiting(list, &mut bound, dest, src);
            mgr.execute_copy(list, dest, src, mode);
        }
    }
    bound
}

/// Returns the host DXR TLAS GPU VA for `console_tlas_va` (keeping its buffer
/// alive on `list`), or the valid empty dummy TLAS if not built yet.
pub(crate) fn tlas_gpu_va(list: &HostList, console_tlas_va: u64) -> u64 {
    let Some(mgr) = manager() else { return 0 };
    let mut hit = None;
    if console_tlas_va != 0 {
        // The mirror, not `as_map`: this is called for every draw of every
        // list, and `as_map` is written by every BLAS build (ReTerry
        // `cc56c98`; v0.9.0 `hwrt.rs:6236`).
        let tlas = mgr.tlas_map.read().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = mirror_find(&tlas, console_tlas_va) {
            STATS[6].fetch_add(1, Ordering::Relaxed);
            let (_, gpu_va, slot) = &tlas[at];
            // The clone (one AddRef) is taken so the guard can be dropped
            // before `first_use`/`keep`: those take the list's deferred lock,
            // which a submitting list holds while its `at_submit` signature
            // install takes `tlas_map.write` — keeping the read guard across
            // them would invert the two locks (a recorded draw against a
            // list being submitted).
            hit = Some((*gpu_va, slot.buffer.clone()));
        } else {
            STATS[7].fetch_add(1, Ordering::Relaxed);
        }
    }
    if let Some((gpu_va, buffer)) = hit {
        // Kept once per list and buffer, not once per draw: the second draw
        // naming the same top level pays a set lookup (and the clone above).
        if list.first_use((1usize << 61) | (buffer.as_raw() as usize)) {
            list.keep(&buffer);
        }
        return gpu_va;
    }
    list.keep(&mgr.empty_tlas.buffer);
    mgr.empty_tlas.gpu_va
}

/// Returns `(host_tlas_gpu_va, kept_resource)` for a host descriptor heap SRV.
pub(crate) fn tlas_for_descriptor(console_tlas_va: u64) -> Option<(u64, ID3D12Resource)> {
    let mgr = manager()?;
    if console_tlas_va != 0 {
        let tlas = mgr.tlas_map.read().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = mirror_find(&tlas, console_tlas_va) {
            STATS[6].fetch_add(1, Ordering::Relaxed);
            return Some((tlas[at].1, tlas[at].2.buffer.clone()));
        }
        STATS[7].fetch_add(1, Ordering::Relaxed);
    }
    Some((mgr.empty_tlas.gpu_va, mgr.empty_tlas.buffer.clone()))
}

/// Evicts any host acceleration structures keyed inside `[at, at + len)` when
/// the title frees or unmaps that memory.
pub(crate) fn title_memory_freed(at: usize, len: usize) {
    title_memory_freed_many(&[(at as u64, len as u64)]);
}

/// Whether a page-mapping copy's unmapped ranges reach [`title_memory_freed_many`]
/// once at its end (`LVINUX_HW_RT_FREED_GATHERED`, on unless `0`) rather
/// than a page at a time. Each call walks every table here (11,000-13,000
/// structures and as many decoded index buffers after a few minutes of
/// driving) under their write locks: a page at a time that was 97% of the
/// title's page-mapping copies, about 80 us a page, calls of 400-7,000
/// pages taking 20-105 ms on the title's thread (the frame waits for it),
/// and more the longer the drive, as the tables grow.
pub(crate) fn freed_gathered() -> bool {
    crate::toggled!("LVINUX_HW_RT_FREED_GATHERED")
}

/// `ranges` (`(address, length)`, in any order) joined, in order.
fn joined_spans(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut spans: Vec<(u64, u64)> = ranges.iter().filter(|r| r.1 != 0).map(|&(at, len)| (at, at.saturating_add(len))).collect();
    spans.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for (lo, hi) in spans {
        match joined.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => joined.push((lo, hi)),
        }
    }
    joined
}

/// Whether `va` is inside one of `spans` (joined, in order).
fn in_spans(spans: &[(u64, u64)], va: u64) -> bool {
    let i = spans.partition_point(|s| s.1 <= va);
    spans.get(i).is_some_and(|s| s.0 <= va)
}

/// [`title_memory_freed`] of many ranges: each table walked once for all.
pub(crate) fn title_memory_freed_many(ranges: &[(u64, u64)]) {
    if !requested() {
        return;
    }
    let spans = joined_spans(ranges);
    if spans.is_empty() {
        return;
    }
    let Some(mgr) = manager() else { return };
    let gone = |va: u64| in_spans(&spans, va);
    let mut map = mgr.as_map.write().unwrap_or_else(|e| e.into_inner());
    let before = map.len();
    map.retain(|&va, _| !gone(va));
    let mut removed = before - map.len();
    // The mirror's entries in those spans go with the map's, under the same
    // lock; their buffers are retired past the fences below, so a lookup
    // that raced the removal still names a live, built top level.
    let retired: Vec<TlasSlot> = {
        let mut tlas = mgr.tlas_map.write().unwrap_or_else(|e| e.into_inner());
        let mut retired = Vec::new();
        let mut i = 0;
        while i < tlas.len() {
            if gone(tlas[i].0) {
                retired.push(tlas.swap_remove(i).2);
            } else {
                i += 1;
            }
        }
        retired
    };
    drop(map);
    for slot in retired {
        retire_resource(slot.buffer);
    }
    mgr.hide(gone);
    // Requests waiting for a structure there go with it, and the demote
    // checks that named them ([`BlasQueue::forget`]): a freed address
    // re-requested and deferred must not inherit a stale check.
    removed += mgr.queue.lock().unwrap_or_else(|e| e.into_inner()).forget(gone);
    // Nor are those evicted built again.
    mgr.lru.lock().unwrap_or_else(|e| e.into_inner()).forget(gone);
    {
        let mut ibs = mgr.decoded_ibs.write().unwrap_or_else(|e| e.into_inner());
        let before = ibs.len();
        ibs.retain(|&(ib_va, ..), _| !gone(ib_va));
        let dropped = before - ibs.len();
        if dropped > 0 {
            // A cached decode whose title memory is gone, counted for the
            // report line (`STATS[17]`).
            STATS[17].fetch_add(dropped as u64, Ordering::Relaxed);
        }
    }
    {
        let mut vibs = mgr.validated_ibs.write().unwrap_or_else(|e| e.into_inner());
        vibs.retain(|&(ib_va, ..), _| !gone(ib_va));
    }
    if removed > 0 {
        mgr.as_map_version.fetch_add(1, Ordering::Release);
        STATS[5].fetch_add(removed as u64, Ordering::Relaxed);
    }
}


#[cfg(test)]
mod tests {
    use super::{AsKind, FAR_BITS, LEASE_MIN, LEASE_SPARE, LeasePool, NAN_BITS, SANITIZE_HLSL, lift_class, may_reuse_in_place, sane_position, sane_triangle};
    use super::{Backlog, BlasJob, Budget, Caps, Remap, chunks, in_spans, joined_spans, marked_active, remap_lookup, table_entries};
    use std::collections::HashSet;
    use lvinux_shader::emit::RayQueries;

    const SMALL: Caps = Caps { builds: 2, bytes: 100, refits: 3 };

    /// Evaluated by `cargo xwin check --all-targets`: these lanes' tests
    /// cannot run on a host without Windows, so a perturbed decision must
    /// fail the build itself (the `indirect.rs` `direct_tests` technique).
    /// Sabotage, each red at its own line below: `may_reuse_in_place`'s
    /// `Tlas => !copied` answer `true`; `fast_remap` answer `stamp != 0`;
    /// `caps_for` govern `report` too; `skip_applies` skip in `report`.
    const _: () = assert!(super::may_reuse_in_place(super::AsKind::Tlas, false, 2));
    const _: () = assert!(!super::may_reuse_in_place(super::AsKind::Tlas, true, 2));
    const _: () = assert!(!super::may_reuse_in_place(super::AsKind::Blas, false, 2));
    const _: () = assert!(super::fast_remap(0));
    const _: () = assert!(!super::fast_remap(1));
    const _: () = assert!(super::caps_for(super::ContentSkip::On).builds == 24);
    const _: () = assert!(super::caps_for(super::ContentSkip::Report).builds == super::CAPS.builds);
    const _: () = assert!(super::skip_applies(super::ContentSkip::On, super::TlasSkipDecision::Skip));
    const _: () = assert!(!super::skip_applies(super::ContentSkip::Report, super::TlasSkipDecision::Skip));

    /// `LVINUX_HW_RT_FEEDBACK_STRIDE` (off by default): unset, the period is
    /// 1 and every TLAS build samples the card's BLAS marks, as before the
    /// cadence; asked, every [`super::FEEDBACK_FRAME_STRIDE`]-th frame (30
    /// samples inside the 120-frame keep window, ReTerry v0.9.0 `6161d06`).
    /// Sabotage, red at its own line below: restore per-build sampling by
    /// making `feedback_period` answer 1 in both cases.
    const _: () = assert!(super::feedback_period(false) == 1);
    const _: () = assert!(super::feedback_period(true) == super::FEEDBACK_FRAME_STRIDE);
    const _: () = assert!(super::samples_feedback(0, false) && super::samples_feedback(1, false));
    const _: () = assert!(super::samples_feedback(0, true));
    const _: () = assert!(super::samples_feedback(4, true) && super::samples_feedback(120, true));
    const _: () = assert!(!super::samples_feedback(1, true) && !super::samples_feedback(3, true));
    const _: () = assert!(super::BLAS_KEEP_FRAMES / super::FEEDBACK_FRAME_STRIDE == 30);

    /// ReTerry `7645e47`+`cf00bba`: the barrier form follows the list's
    /// interface, the device's enhanced-barrier support and
    /// `LVINUX_HW_RT_ENHANCED_BARRIERS`; with any absent the post-`cf00bba`
    /// legacy shape is taken (targeted per-structure UAV barriers in a wave,
    /// one untargeted before a batch) — in particular a list that exposes
    /// `ID3D12GraphicsCommandList7` on a device that does not report
    /// `EnhancedBarriersSupported` takes the legacy shape, where `Barrier`
    /// would be illegal. Sabotage: drop the device term (or negate the
    /// conjunction, or replace it with `||`) and the assertions below fail at
    /// const-eval time (E0080). The emitted barrier ordering can only be
    /// observed on the card — this host has no device.
    const _: () = assert!(super::uses_enhanced_barriers(true, true, true));
    const _: () = assert!(
        !super::uses_enhanced_barriers(true, false, true),
        "list7 without device support takes the legacy shape"
    );
    const _: () = assert!(!super::uses_enhanced_barriers(false, true, true));
    const _: () = assert!(
        !super::uses_enhanced_barriers(true, true, false),
        "the switch off takes the legacy shape"
    );
    const _: () = assert!(!super::uses_enhanced_barriers(false, false, false));

    /// A structure copy aliases only where the destination is the source
    /// structure: CLONE and COMPACT. VISUALIZE, SERIALIZE and DESERIALIZE
    /// carry their own destination layouts and are skipped instead.
    #[test]
    fn structure_copies_alias_only_clone_and_compact() {
        assert!(super::copy_aliases(0), "CLONE");
        assert!(super::copy_aliases(1), "COMPACT");
        for mode in [2, 3, 4, 5, u32::MAX] {
            assert!(!super::copy_aliases(mode), "mode {mode}");
        }
    }

    /// NIT 3 (`freshreview-rt.md`): a copy mode with no host data path warns
    /// once — the real modes at places of their own, a mode past D3D12's
    /// range at one further place — and every mode a title can pass has a
    /// place.
    ///
    /// Sabotage: make `copy_skip_slot`'s `_` arm `mode as usize`, and the
    /// last loop fails (`5` and `u32::MAX` are past the array).
    #[test]
    fn a_copy_skip_is_warned_once_per_mode() {
        use super::{COPY_SKIP_WARNED, copy_skip_slot};
        assert_eq!(copy_skip_slot(2), 0, "VISUALIZE");
        assert_eq!(copy_skip_slot(3), 1, "SERIALIZE");
        assert_eq!(copy_skip_slot(4), 2, "DESERIALIZE");
        for mode in [5, 6, u32::MAX] {
            assert_eq!(copy_skip_slot(mode), 3, "mode {mode} shares the out-of-range place");
        }
        for mode in [0, 1, 2, 3, 4, 5, u32::MAX] {
            assert!(
                copy_skip_slot(mode) < COPY_SKIP_WARNED.len(),
                "mode {mode} has a place: an out-of-range index would panic instead of warning once"
            );
        }
    }

    /// NIT 2 (`freshreview-rt.md`, round 4): a copy skipped for a source whose
    /// build may not have run, or whose address the host never saw, is logged
    /// for the first eight and then every power of two — the cadence the refit
    /// and clamp warnings use — so a title that copies every frame cannot fill
    /// the log.
    ///
    /// Sabotage: narrow the first-eight term to `n <= 4`, and the `n = 5`
    /// assertion fails (8 alone cannot show it: 8 is a power of two anyway);
    /// drop the power term, and `16` fails.
    #[test]
    fn a_copy_skip_is_logged_eight_then_powers_of_two() {
        use super::copy_skip_logged;
        for n in 1..=8 {
            assert!(copy_skip_logged(n), "the first eight: {n}");
        }
        for n in [9, 10, 11, 12, 15, 17, 24, 63, 100, u64::MAX] {
            assert!(!copy_skip_logged(n), "not a power of two past eight: {n}");
        }
        for n in [16, 32, 64, 1024, 1 << 40] {
            assert!(copy_skip_logged(n), "a power of two: {n}");
        }
    }

    /// NIT 2 (`freshreview-rt.md`, round 4): the `hardware RT` report line's
    /// wording and counter order, the copy counters beside the gating that
    /// counts them included. Every field carries a value of its own, so a
    /// swapped pair or a moved segment changes the text.
    ///
    /// Sabotage: swap `copy_refused` and `copy_unseen` in `report_text`, and
    /// the equality fails.
    #[test]
    fn the_hardware_rt_report_line_names_its_counters_in_order() {
        use super::{ReportCounts, report_text};
        let c = ReportCounts {
            blas: 11,
            tlas: 12,
            built: 101,
            refit: 102,
            rebuilt: 103,
            rehydrated: 104,
            builds: 105,
            tlas_found: 106,
            tlas_missed: 107,
            copies: 108,
            copy_refused: 109,
            copy_unseen: 110,
            freed: 111,
            quant24_vbs: 112,
            meshlet_ibs: 113,
            decoded_mb: 114,
            cache_dropped: 115,
            blas_prep_ms: 116,
            tlas_prep_ms: 117,
            skipped_unchanged: 118,
            as_memory_mb: 119,
        };
        let expected = concat!(
            "hardware RT: BLAS live 11 (built 101, refit 102, refit->rebuild 103, rehydrated 104), TLAS live 12 ",
            "(builds 105), TLAS asked 106 found / 107 misses (console TLAS with no host one), copies 108 (109 ",
            "refused unbuilt, 110 source unseen), freed with title memory 111, ",
            "quant24 VB 112 / meshlet IB 113 decoded (114 MB), meshlet IB cache dropped 115, BLAS prep 116 ms, ",
            "TLAS prep 117 ms, skipped unchanged 118, AS memory 119 MB",
        );
        assert_eq!(report_text(&c), expected);
    }

    /// NIT 4 (`freshreview-rt.md`), round-2 NIT 3: a title descriptor count is
    /// capped at [`super::SANITIZE_MOST`] like the sanitising copies' vertex
    /// and triangle counts, **and** at the pages readable at the array: a
    /// corrupt count can neither size a host allocation of gigabytes nor walk
    /// the title's array past its end (the count alone cannot know where the
    /// array ends; a page that cannot be read can).
    ///
    /// Sabotage: make `capped_count` answer `count as usize` unbounded, and
    /// the `SANITIZE_MOST + 1` and `u32::MAX` assertions fail; drop the
    /// readable-page term (`want.min(readable)`), and `past the readable
    /// pages` fails (it answers 64, walking the uncommitted page).
    #[test]
    fn a_title_descriptor_count_past_the_bound_is_clamped() {
        use super::{SANITIZE_MOST, capped_count};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // Three pages reserved, the first two committed (as `readable_len`'s
        // own test); the last 64 readable bytes hold eight 8-byte entries.
        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 3 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 2 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        let inside = base + 64;
        assert_eq!(capped_count(0, inside, 8, "test"), 0);
        assert_eq!(capped_count(4, inside, 8, "test"), 4, "within the readable pages: kept");
        let end = base + (2 << 12) - 64;
        assert_eq!(capped_count(8, end, 8, "test"), 8, "the last readable entries: kept");
        assert_eq!(
            capped_count(64, end, 8, "test"),
            8,
            "past the readable pages: clamped, not walked into the uncommitted page"
        );
        assert_eq!(capped_count(64, 0, 8, "test"), 0, "no address: no entries");
        // Past the module's bound, clamped even where every page is readable:
        // a 4 MiB, one-byte-element array.
        // SAFETY: plain allocation, freed below.
        let big = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                SANITIZE_MOST as usize + 64,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as u64;
        assert_ne!(big, 0);
        assert_eq!(capped_count(SANITIZE_MOST, big, 1, "test"), SANITIZE_MOST as usize, "at the bound: kept");
        assert_eq!(capped_count(SANITIZE_MOST + 1, big, 1, "test"), SANITIZE_MOST as usize, "past it: clamped");
        assert_eq!(capped_count(u32::MAX, big, 1, "test"), SANITIZE_MOST as usize);
        // SAFETY: our reservations.
        unsafe {
            VirtualFree(big as _, 0, MEM_RELEASE);
            VirtualFree(base as _, 0, MEM_RELEASE);
        };
    }

    /// RISK 1 (`freshreview-rt.md`): a copy aliases only a source whose build
    /// will have run by the time the destination's readers do: the build was
    /// submitted, or it was recorded into the copying recording (its commands
    /// run first). A build recorded into another list that may be submitted
    /// after the copy's is not aliased.
    ///
    /// Sabotage: make `copy_may_alias` answer `false` (or `built` only), and
    /// the "recorded into this recording" assertion fails.
    #[test]
    fn a_copy_aliases_only_a_source_whose_build_will_have_run() {
        use super::copy_may_alias;
        assert!(!copy_may_alias(false, false), "a build in another list that may submit later: skipped");
        assert!(copy_may_alias(true, false), "a submitted build: aliased");
        assert!(copy_may_alias(false, true), "recorded into this recording: its commands run first");
        assert!(copy_may_alias(true, true));
    }

    /// The probe behind [`super::copy_may_alias`] inserts the token it tests
    /// ([`super::HostList::first_use`]), so a token it did not find is moved to
    /// one no recording holds: a later copy must not read the probe's own
    /// insert as a build of the source into this recording. A copy in another
    /// list is answered from the recorded host list alone and never probes —
    /// it cannot disturb the recording that took the build.
    ///
    /// Sabotage: drop the `compare_exchange` rotation in
    /// [`super::build_in_recording`], and `the refused probe's own insert` fails
    /// (the second probe finds the first probe's insert).
    #[test]
    fn a_build_probe_does_not_leave_its_own_insert_read_as_a_build() {
        use super::{build_in_recording, build_token_key, next_build_token};
        use std::collections::HashSet;
        use std::sync::atomic::{AtomicU64, Ordering};
        // The per-recording set `HostList::first_use` keeps (`insert` answers
        // as `first_use` does: true when it was not there).
        let mut recording = HashSet::new();
        let at = AtomicU64::new(0);
        let this_list = 0x1_0000usize;
        assert!(!build_in_recording(0, &at, this_list, |key| recording.insert(key)), "no build recorded: not this recording");
        // A build into this recording: its token in the set and on the
        // structure ([`super::note_build_recorded`]).
        let here = next_build_token();
        recording.insert(build_token_key(here));
        at.store(here, Ordering::Release);
        assert!(
            build_in_recording(this_list, &at, this_list, |key| recording.insert(key)),
            "recorded here: the copy may alias"
        );
        // A copy in another list: refused from the recorded host list, whose
        // recording's set is not even probed.
        assert!(
            !build_in_recording(this_list, &at, 0x2_0000, |_| panic!("another list's set was probed")),
            "another list: refused"
        );
        // A build of an earlier recording of this same host list (reset
        // since): its token is not in the set now.
        let stale = next_build_token();
        at.store(stale, Ordering::Release);
        assert!(
            !build_in_recording(this_list, &at, this_list, |key| recording.insert(key)),
            "an earlier recording of this list: refused"
        );
        assert!(
            !build_in_recording(this_list, &at, this_list, |key| recording.insert(key)),
            "the refused probe's own insert is not read as a build"
        );
    }

    /// Darner `353404b`: a TLAS is reused in place for a second holder (two
    /// `LVINUX_THIN` workers in the same build), but never once a copy aliases
    /// its buffer; a BLAS still needs its `Arc` to be the only one.
    ///
    /// Sabotage: make `AsKind::Tlas => !copied` say `true`, and the second
    /// and third assertions fail; make `AsKind::Blas => holders == 1` say
    /// `true`, and the last two fail.
    #[test]
    fn a_copied_tlas_is_never_reused_in_place_and_a_shared_blas_is_not_either() {
        assert!(may_reuse_in_place(AsKind::Tlas, false, 2), "a second worker's Arc does not stop a TLAS reuse");
        assert!(!may_reuse_in_place(AsKind::Tlas, true, 1), "an aliased TLAS buffer is never rebuilt in place");
        assert!(
            !may_reuse_in_place(AsKind::Tlas, true, 2),
            "the copied flag alone refuses, whatever the holder count"
        );
        assert!(may_reuse_in_place(AsKind::Blas, false, 1));
        assert!(!may_reuse_in_place(AsKind::Blas, false, 2), "a copy or a table in flight holds the BLAS");
        assert!(!may_reuse_in_place(AsKind::Blas, true, 2));
    }

    /// A frame that writes no `g_used` mark (with
    /// `LVINUX_HW_RT_FEEDBACK_STRIDE=1`, three of four) binds `REMAP_HLSL`'s
    /// `remap_fast`: a second entry with the same remap, no mark store and no
    /// `g_stats` atomics. Sabotage: make `fast_remap` answer `stamp != 0`,
    /// and the first three assertions fail; put a mark or a count in
    /// `remap_fast` and its text assertions fail.
    #[test]
    fn a_build_with_no_mark_uses_the_zero_lds_remap_entry() {
        assert!(super::fast_remap(0));
        assert!(!super::fast_remap(1));
        assert!(!super::fast_remap(u32::MAX));
        let fast = super::REMAP_HLSL
            .split("void remap_fast")
            .nth(1)
            .expect("remap_fast is a second entry of REMAP_HLSL");
        assert!(!fast.contains("g_used"), "no mark is written");
        assert!(!fast.contains("g_stats"), "no count is recorded");
        assert!(!fast.contains("WaveActiveCountBits"));
        assert!(fast.contains("d3.x &= 0x00FFFFFFu"), "a miss still masks the instance");
        let code = crate::host::compile(
            super::REMAP_HLSL,
            windows::core::s!("remap_fast"),
            windows::core::s!("cs_6_0"),
        );
        assert!(code.is_ok_and(|c| !c.is_empty()), "remap_fast compiles");
    }

    /// The TLAS mirror keeps one entry per console address, gives the replaced
    /// payload back (its buffer is retired by the caller rather than dropped
    /// under a reader), and removes by address. Sabotage: make `mirror_put`
    /// push without looking for the address, and the "one entry, the old
    /// payload back" assertions fail.
    #[test]
    fn the_tlas_mirror_keeps_one_entry_per_console_address() {
        let mut mirror: Vec<(u64, u64, u64)> = Vec::new();
        assert_eq!(super::mirror_put(&mut mirror, 0x100, 0xA000, 1), None);
        assert_eq!(super::mirror_put(&mut mirror, 0x200, 0xB000, 2), None);
        assert_eq!(mirror.len(), 2);
        assert_eq!(super::mirror_find(&mirror, 0x200), Some(1));
        assert_eq!(super::mirror_find(&mirror, 0x300), None);
        assert_eq!(super::mirror_put(&mut mirror, 0x100, 0xA100, 3), Some(1));
        assert_eq!(mirror.len(), 2, "one entry per console address");
        assert_eq!(mirror[super::mirror_find(&mirror, 0x100).unwrap()], (0x100, 0xA100, 3));
        assert_eq!(super::mirror_remove(&mut mirror, 0x100), Some(3));
        assert_eq!(mirror.len(), 1);
        assert_eq!(super::mirror_remove(&mut mirror, 0x100), None);
        assert_eq!(super::mirror_find(&mirror, 0x200), Some(0));
    }

    /// A top level is left in place only when every part of its recorded
    /// content is the same: the switch on, the same host buffer, the instance
    /// copy readable at the recorded revision, the BLAS table at the recorded
    /// generation, the same count and flags. `report` never applies a skip.
    /// Sabotage: flip the last comparison to `sig.stamps == stamps`, and the
    /// `Skip` case reads `ContentChanged`; make `skip_applies` accept
    /// `report`, and its assertion fails.
    #[test]
    fn a_tlas_is_skipped_only_when_its_content_and_the_blas_table_are_unchanged() {
        use super::{ContentSkip, TlasSig, TlasSkipDecision, skip_applies, tlas_skip_decision};
        let sig = TlasSig { gpu_va: 0xA000, count: 3, flags: 0x5, version: 7, stamps: vec![11] };
        let stamps = [11u64];
        let d = |mode: ContentSkip,
                 sig: Option<&TlasSig>,
                 gpu_va: u64,
                 count: u32,
                 flags: u32,
                 version: u64,
                 stamps: Option<&[u64]>| {
            tlas_skip_decision(mode, sig, gpu_va, count, flags, version, stamps)
        };
        assert_eq!(d(ContentSkip::Off, Some(&sig), 0xA000, 3, 0x5, 7, Some(&stamps)), TlasSkipDecision::Disabled);
        assert_eq!(d(ContentSkip::On, None, 0xA000, 3, 0x5, 7, Some(&stamps)), TlasSkipDecision::NoPriorBuild);
        assert_eq!(d(ContentSkip::On, Some(&sig), 0xB000, 3, 0x5, 7, Some(&stamps)), TlasSkipDecision::BufferChanged);
        assert_eq!(d(ContentSkip::On, Some(&sig), 0xA000, 3, 0x5, 7, None), TlasSkipDecision::ContentUnknown);
        assert_eq!(d(ContentSkip::On, Some(&sig), 0xA000, 3, 0x5, 8, Some(&stamps)), TlasSkipDecision::TableChanged);
        assert_eq!(d(ContentSkip::On, Some(&sig), 0xA000, 4, 0x5, 7, Some(&stamps)), TlasSkipDecision::CountChanged);
        assert_eq!(d(ContentSkip::On, Some(&sig), 0xA000, 3, 0x4, 7, Some(&stamps)), TlasSkipDecision::FlagsChanged);
        let other = [12u64];
        assert_eq!(d(ContentSkip::On, Some(&sig), 0xA000, 3, 0x5, 7, Some(&other)), TlasSkipDecision::ContentChanged);
        let skip = d(ContentSkip::On, Some(&sig), 0xA000, 3, 0x5, 7, Some(&stamps));
        assert_eq!(skip, TlasSkipDecision::Skip);
        assert!(skip_applies(ContentSkip::On, skip));
        assert!(!skip_applies(ContentSkip::Report, skip), "report counts what it would skip; it never skips");
        assert!(!skip_applies(ContentSkip::On, TlasSkipDecision::ContentChanged));
    }

    /// `LVINUX_HW_RT_CONTENT_SKIP=1` arms AMD-4K `d663734`'s governor: 24
    /// builds+rehydrates a frame, and none of the byte or refit caps move.
    /// Off and report keep today's 256 (`CAPS`). Sabotage: make `caps_for`
    /// answer `CAPS` for `On`, and the first two assertions fail; drop the
    /// `builds < caps.builds` test in `Budget::admit`, and the 25th is given.
    #[test]
    fn the_content_skip_switch_caps_builds_at_the_amd_governors_twenty_four() {
        use super::{CAPS, ContentSkip, caps_for};
        let on = caps_for(ContentSkip::On);
        assert_eq!(on.builds, super::GOVERNED_BUILDS_PER_FRAME);
        assert_eq!(on.builds, 24);
        assert_eq!((on.bytes, on.refits), (CAPS.bytes, CAPS.refits), "only the count is governed");
        for mode in [ContentSkip::Off, ContentSkip::Report] {
            let caps = caps_for(mode);
            assert_eq!((caps.builds, caps.bytes, caps.refits), (CAPS.builds, CAPS.bytes, CAPS.refits), "{mode:?}");
        }
        let mut budget = Budget::new(on);
        budget.roll(1);
        for n in 0..super::GOVERNED_BUILDS_PER_FRAME {
            assert!(budget.admit(BlasJob::Build, 0), "build {} of the cap fits", n + 1);
        }
        assert!(!budget.admit(BlasJob::Build, 0), "the 25th waits for the next frame");
    }

    /// Mode 1 replaces `PREFER_FAST_BUILD` with `PREFER_FAST_TRACE` on top
    /// levels and on bottom levels built without `ALLOW_UPDATE`; `all` on
    /// every build; `report` changes nothing, so its changed count is 0. Every
    /// other bit stays as the title asked, and an update never counts as
    /// changed (it keeps the flags of the build it updates). Sabotage: drop
    /// the `|| flags & ALLOW_UPDATE == 0` in mode 1, and the bottom
    /// never-refitted case reads unchanged; make report replace, and its
    /// assertions fail.
    #[test]
    fn fast_trace_replaces_fast_build_only_where_the_switch_says() {
        use super::{ALLOW_UPDATE_BIT, FastTrace, PREFER_FAST_BUILD_BIT, PREFER_FAST_TRACE_BIT, fast_trace_flags, rt_build_kind, rt_flags_changed};
        // Bits only this test needs (the title's flags carry them through
        // untouched; the switch never looks at them).
        const ALLOW_COMPACTION_BIT: u32 = 0x2;
        const MINIMIZE_MEMORY_BIT: u32 = 0x10;
        let build = PREFER_FAST_BUILD_BIT;
        let refittable = ALLOW_UPDATE_BIT | PREFER_FAST_BUILD_BIT;
        assert_eq!(fast_trace_flags(FastTrace::Mode1, true, build), PREFER_FAST_TRACE_BIT, "top: replaced");
        assert_eq!(
            fast_trace_flags(FastTrace::Mode1, true, ALLOW_COMPACTION_BIT | MINIMIZE_MEMORY_BIT | build),
            ALLOW_COMPACTION_BIT | MINIMIZE_MEMORY_BIT | PREFER_FAST_TRACE_BIT,
            "every other bit stays"
        );
        assert_eq!(fast_trace_flags(FastTrace::Mode1, false, build), PREFER_FAST_TRACE_BIT, "bottom, never refitted: replaced");
        assert_eq!(
            fast_trace_flags(FastTrace::Mode1, false, refittable),
            refittable,
            "bottom, ALLOW_UPDATE: kept (it can be refitted)"
        );
        assert_eq!(
            fast_trace_flags(FastTrace::All, false, refittable),
            ALLOW_UPDATE_BIT | PREFER_FAST_TRACE_BIT,
            "all: replaced too"
        );
        assert_eq!(
            fast_trace_flags(FastTrace::Mode1, true, PREFER_FAST_TRACE_BIT),
            PREFER_FAST_TRACE_BIT,
            "already tracing: unchanged"
        );
        for top in [false, true] {
            for flags in [0, build, refittable, ALLOW_COMPACTION_BIT | MINIMIZE_MEMORY_BIT] {
                assert_eq!(fast_trace_flags(FastTrace::Report, top, flags), flags, "report changes nothing");
                assert!(!rt_flags_changed(FastTrace::Report, top, flags, false), "so its changed count is 0");
            }
        }
        assert!(rt_flags_changed(FastTrace::Mode1, true, 0, false), "a top level with neither bit gains FAST_TRACE");
        assert!(rt_flags_changed(FastTrace::Mode1, false, build, false));
        assert!(!rt_flags_changed(FastTrace::Mode1, false, refittable, false));
        assert!(!rt_flags_changed(FastTrace::Mode1, false, build, true), "an update keeps its build's flags");
        // The kinds, gimmzy/larp's mapping.
        assert_eq!(rt_build_kind(true, false, false), 0);
        assert_eq!(rt_build_kind(true, true, true), 1);
        assert_eq!(rt_build_kind(false, false, true), 2);
        assert_eq!(rt_build_kind(false, false, false), 3);
        assert_eq!(rt_build_kind(false, true, false), 4);
    }

    /// #3706: every size the title is told, at prebuild and after a build,
    /// is a multiple of 256, so what the title places after a structure
    /// keeps its alignment, whatever the host's own numbers are.
    #[test]
    fn every_size_told_to_the_title_is_a_multiple_of_256() {
        use super::{PostbuildAnswer, postbuild_answer, told_size};
        for host in [0, 1, 8, 200, 256, 257, 0x1234_5678, 0x1_0000_0008] {
            let told = told_size(host);
            assert!(told >= host.max(256) && told.is_multiple_of(256) && told - host.max(256) < 256, "{host:#x} -> {told:#x}");
            for kind in [0, 3] {
                assert_eq!(postbuild_answer(kind, host), PostbuildAnswer::Size(told), "kind {kind}");
            }
        }
        // A compacted size is never more than the size told at prebuild.
        assert_eq!(postbuild_answer(0, told_size(1000)), PostbuildAnswer::Size(told_size(1000)));
        assert!(matches!(postbuild_answer(2, 0x1234), PostbuildAnswer::Host(_, 16)));
        for kind in [1, 0x10, 7] {
            assert_eq!(postbuild_answer(kind, 0x1234), PostbuildAnswer::Skip);
        }
    }

    /// The ranges a page-mapping copy unmapped, joined once: what is
    /// inside one of them and only that is gone, as a page at a time.
    #[test]
    fn freed_ranges_joined_name_what_each_alone_names() {
        let ranges = [(0x3000, 0x1000), (0x1000, 0x1000), (0x2000, 0x1000), (0x9000, 0x2000), (0x5000, 0), (0x9800, 0x100)];
        let spans = joined_spans(&ranges);
        assert_eq!(spans, vec![(0x1000, 0x4000), (0x9000, 0xb000)]);
        for va in (0..0xc000u64).step_by(0x80) {
            let alone = ranges.iter().any(|&(at, len)| at <= va && va < at + len);
            assert_eq!(in_spans(&spans, va), alone, "{va:#x}");
        }
        assert!(joined_spans(&[(0x1000, 0)]).is_empty());
    }

    fn order(taken: Vec<(u64, u64, BlasJob)>) -> Vec<u64> {
        taken.into_iter().map(|(k, _, _)| k).collect()
    }

    #[test]
    fn waiting_builds_go_oldest_first_and_none_waits_for_ever() {
        let mut budget = Budget::new(SMALL);
        let mut q: Backlog<u64> = Backlog::new();
        for k in 1..=5 {
            q.push(k, k, BlasJob::Build, 10);
        }
        budget.roll(1);
        assert_eq!(order(q.take(&mut budget)), [1, 2]);
        // A newer request for one waiting keeps its first place.
        assert!(!q.push(4, 40, BlasJob::Rehydrate, 10));
        q.push(6, 6, BlasJob::Build, 10);
        assert_eq!(order(q.take(&mut budget)), Vec::<u64>::new(), "the frame's budget is spent");
        budget.roll(2);
        let taken = q.take(&mut budget);
        assert_eq!(taken.iter().map(|t| (t.0, t.1)).collect::<Vec<_>>(), [(3, 3), (4, 40)]);
        budget.roll(3);
        assert_eq!(order(q.take(&mut budget)), [5, 6]);
        assert_eq!(q.len(), 0);
    }

    #[test]
    fn one_build_past_the_byte_cap_still_goes_alone_and_none_passes_it() {
        let mut budget = Budget::new(SMALL);
        let mut q: Backlog<u64> = Backlog::new();
        q.push(1, 1, BlasJob::Build, 10);
        q.push(2, 2, BlasJob::Build, 1_000);
        q.push(3, 3, BlasJob::Build, 1);
        budget.roll(1);
        // 2 does not fit after 1; 3 would, but does not pass it.
        assert_eq!(order(q.take(&mut budget)), [1]);
        budget.roll(2);
        assert_eq!(order(q.take(&mut budget)), [2], "alone in its frame, whatever its size");
        budget.roll(3);
        assert_eq!(order(q.take(&mut budget)), [3]);
    }

    #[test]
    fn refits_have_their_own_budget_and_order() {
        let mut budget = Budget::new(SMALL);
        let mut q: Backlog<u64> = Backlog::new();
        for k in 1..=3 {
            q.push(k, k, BlasJob::Build, 10);
        }
        for k in 10..=14 {
            q.push(k, k, BlasJob::Refit, 0);
        }
        budget.roll(1);
        assert_eq!(order(q.take(&mut budget)), [1, 2, 10, 11, 12]);
        budget.roll(2);
        assert_eq!(order(q.take(&mut budget)), [3, 13, 14]);
        assert_eq!(budget.roll(3), Some((1, 0)));
    }

    #[test]
    fn a_freed_structure_stops_waiting() {
        let mut q: Backlog<u64> = Backlog::new();
        for k in [0x100, 0x200, 0x300] {
            q.push(k, k, BlasJob::Build, 1);
        }
        assert_eq!(q.retain(|k| k != 0x200), 1);
        assert_eq!(q.keys().collect::<Vec<_>>(), [0x100, 0x300]);
        assert!(q.remove(0x100).is_some());
        assert_eq!(q.keys().collect::<Vec<_>>(), [0x300]);
    }

    #[test]
    fn instances_of_a_blas_not_built_yet_are_masked_never_given_its_old_structure() {
        let live = [(0x1000, 0xA000), (0x2000, 0xB000)];
        // 0x2000 has an old structure but its new build waits; 0x3000 has none yet.
        let waiting: HashSet<u64> = [0x2000, 0x3000].into_iter().collect();
        let (table, named) = table_entries(4096, &live, &waiting);
        assert_eq!(remap_lookup(&table, 0x1000), Remap::Host(0xA000));
        assert_eq!(remap_lookup(&table, 0x2000), Remap::NotReady);
        assert_eq!(remap_lookup(&table, 0x3000), Remap::NotReady);
        assert_eq!(remap_lookup(&table, 0x4000), Remap::Missing);
        assert_eq!(named, [0], "the table keeps alive only what it names");
        // Built: named again.
        let (table, _) = table_entries(4096, &live, &HashSet::new());
        assert_eq!(remap_lookup(&table, 0x2000), Remap::Host(0xB000));
    }

    #[test]
    fn the_remap_masks_and_counts_a_blas_not_built_yet_and_compiles() {
        assert!(super::REMAP_HLSL.contains("not_ready = !found;"));
        assert!(super::REMAP_HLSL.contains("g_stats.InterlockedAdd(16, 1, seen)"));
        assert!(super::REMAP_HLSL.contains("uint record_stats;"));
        assert!(super::REMAP_HLSL.contains("WaveActiveCountBits(found)"));
        assert!(!super::REMAP_HLSL.contains("gs_matched"));
        assert!(!super::REMAP_HLSL.contains("GroupMemoryBarrierWithGroupSync"));
        // ReTerry v0.9.0 `6161d06`: a non-sampled frame (`stamp == 0`) never
        // writes the dummy u2 (the 256-byte stats buffer on those builds).
        assert!(super::REMAP_HLSL.contains("if (stamp != 0)"));
        assert!(super::REMAP_HLSL.contains("g_used.Store(at * 4, stamp);"));
        let code = crate::host::compile(super::REMAP_HLSL, windows::core::s!("remap"), windows::core::s!("cs_6_0"));
        assert!(code.is_ok_and(|c| !c.is_empty()), "REMAP_HLSL compiles");
    }

    /// The two constants that make the sampled-feedback cadence safe: 4
    /// frames between samples, and 120 / 4 = 30 samples inside the LRU's keep
    /// window. Sabotage: give `FEEDBACK_FRAME_STRIDE` any value whose division
    /// into `BLAS_KEEP_FRAMES` is not 30, and the last assertion fails.
    #[test]
    fn feedback_is_sampled_every_fourth_frame_and_the_keep_window_holds_thirty() {
        assert_eq!(super::FEEDBACK_FRAME_STRIDE, 4);
        assert_eq!(super::BLAS_KEEP_FRAMES / super::FEEDBACK_FRAME_STRIDE, 30);
    }

    /// [`marked_active`] reads only the populated `(slot, key)` pairs, and
    /// answers what a scan of every slot would (ReTerry v0.9.0 `6161d06`).
    /// Sabotage: flip its comparison to `!= Some(stamp)`, and every positive
    /// assertion fails.
    #[test]
    fn a_feedback_scan_reads_only_populated_slots_and_agrees_with_a_full_scan() {
        let slots = [0u64, 0x2000, 0, 0x1000, 0];
        let marks = [0u32, 7, 7, 7, 7];
        let active: Vec<(u32, u64)> = vec![(1, 0x2000), (3, 0x1000)];
        assert_eq!(marked_active(&marks, 7, &active), [0x2000, 0x1000]);
        assert_eq!(marked_active(&marks, 7, &active), marked(&marks, 7, &slots));
        assert!(marked_active(&marks, 6, &active).is_empty(), "another build's mark names nothing");
        // A slot past the copied words is not read (a short readback).
        assert_eq!(marked_active(&marks[..2], 7, &active), [0x2000]);
    }

    #[test]
    fn blas_work_is_cut_into_chunks_by_count_and_bytes_in_order() {
        assert_eq!(chunks(&[], 4, 100), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(chunks(&[1; 10], 4, 100), [0..4, 4..8, 8..10]);
        assert_eq!(chunks(&[60, 60, 30, 10, 500, 1], 4, 100), [0..1, 1..4, 4..5, 5..6]);
    }

    #[test]
    fn positions_not_finite_or_past_1e10_become_nan_and_others_stay() {
        assert_eq!(FAR_BITS, 1e10f32.to_bits(), "the bound is 1e10");
        let kept = [[0.0, -0.0, 1.0], [1e10, -1e10, 5e9], [f32::MIN_POSITIVE, -3.5, 123_456.78]];
        for p in kept {
            assert_eq!(sane_position(p).map(f32::to_bits), p.map(f32::to_bits), "{p:?} kept as is");
        }
        let far = f32::from_bits(FAR_BITS + 1);
        for p in [[f32::INFINITY, 0.0, 0.0], [0.0, f32::NEG_INFINITY, 0.0], [0.0, 0.0, f32::NAN], [far, 0.0, 0.0], [0.0, -far, 0.0], [1.0, 2.0, -3e38]] {
            let s = sane_position(p);
            assert!(s.iter().all(|c| c.to_bits() == NAN_BITS), "{p:?} becomes NaN (an inactive triangle), got {s:?}");
        }
    }

    /// `LVINUX_HW_RT_EDGE`: the per-geometry extrema the periodic report reads
    /// — largest |component| and the AABB's extent per axis — including a
    /// vertex far outside the rest.
    #[test]
    fn the_extrema_give_the_largest_component_and_the_extent_per_axis() {
        use super::Extrema;
        let mut e = Extrema::new();
        for p in [[0.0, 0.0, 0.0], [1.0, 2.0, 3.0], [-4.0, 0.5, 1.0]] {
            e.add(p);
        }
        assert_eq!(e.max_abs, 4.0, "the largest |component| is the -4");
        assert_eq!(e.extent(), [5.0, 2.0, 3.0], "x -4..1, y 0..2, z 0..3");
        e.add([1e4, -1e4, 2.0]);
        assert_eq!(e.max_abs, 1e4, "one far vertex moves the largest |component|");
        assert_eq!(e.extent(), [10_004.0, 10_002.0, 3.0], "and the box with it");
        e.add([f32::NAN; 3]);
        assert_eq!(e.extent(), [10_004.0, 10_002.0, 3.0], "an insane vertex is left out");
        assert!(Extrema::new().extent().iter().all(|&x| x == 0.0), "no vertex: no box");
    }

    #[test]
    fn triangles_naming_a_vertex_past_the_count_become_0_0_0_in_their_place() {
        assert_eq!(sane_triangle([0, 1, 2], 3), [0, 1, 2]);
        assert_eq!(sane_triangle([2, 2, 2], 3), [2, 2, 2]);
        assert_eq!(sane_triangle([0, 1, 3], 3), [0, 0, 0], "one index at the count");
        assert_eq!(sane_triangle([u32::MAX, 0, 1], 3), [0, 0, 0]);
        assert_eq!(sane_triangle([0, 0, 0], 0), [0, 0, 0], "no vertex: degenerate");
        // A buffer keeps one triangle per triangle: `PrimitiveIndex` stays.
        let ib = [0u32, 1, 2, 7, 1, 2, 3, 4, 5];
        let out: Vec<[u32; 3]> = ib.chunks(3).map(|t| sane_triangle([t[0], t[1], t[2]], 6)).collect();
        assert_eq!(out, [[0, 1, 2], [0, 0, 0], [3, 4, 5]]);
    }

    #[test]
    fn the_card_copies_follow_the_cpu_rules_and_compile() {
        assert!(SANITIZE_HLSL.contains("0x501502F9u"), "copy_vb compares FAR_BITS");
        assert!(SANITIZE_HLSL.contains("0x7FC00000u"), "copy_vb writes NAN_BITS");
        assert!(SANITIZE_HLSL.contains("tri.x >= limit || tri.y >= limit || tri.z >= limit"));
        // ReTerry `7645e47`: one vector load per triangle (three indices) and
        // per position (two or three components), not one scalar load each.
        assert!(!SANITIZE_HLSL.contains("index_at"), "the scalar index helper is gone");
        assert!(SANITIZE_HLSL.contains("g_src.Load3(src_bias + t * 12)"), "32-bit indices: one Load3");
        assert!(SANITIZE_HLSL.contains("g_src.Load2(at & ~3u)"), "16-bit indices: one Load2");
        assert!(SANITIZE_HLSL.contains("mode >= 3 ? g_src.Load3(at) : uint3(g_src.Load2(at), 0u)"));
        for entry in [windows::core::s!("clamp_ib"), windows::core::s!("copy_vb")] {
            let code = crate::host::compile(SANITIZE_HLSL, entry, windows::core::s!("cs_5_1"));
            assert!(code.is_ok_and(|c| !c.is_empty()), "SANITIZE_HLSL compiles");
        }
    }

    /// ReTerry `cf00bba` (`6161d06`, `hwrt.rs:788`): a full meshlet recheck
    /// every 64 frames still lands inside the 120-frame BLAS keep window (at
    /// least one check; at most two), while the header is checked every frame.
    /// Sabotage: set the cadence to 128 and both assertions fail.
    #[test]
    fn a_full_meshlet_recheck_still_lands_inside_the_blas_keep_window() {
        assert_eq!(super::MESHLET_FULL_RECHECK_FRAMES, 64);
        // 120 / 64 = 1.875: one whole check per keep window, the second
        // depending on where the window starts.
        assert_eq!(
            super::BLAS_KEEP_FRAMES / super::MESHLET_FULL_RECHECK_FRAMES,
            1,
            "at least one full check per keep window (120 / 64 = 1.875)"
        );
    }

    #[test]
    fn a_lease_is_never_handed_out_twice_while_held_and_is_reused_once_given_back() {
        let mut pool: LeasePool<u32> = LeasePool::new();
        assert_eq!(LeasePool::<u32>::bucket(1), LEASE_MIN);
        assert_eq!(LeasePool::<u32>::bucket(LEASE_MIN + 1), LEASE_MIN * 2);
        assert_eq!(LeasePool::<u32>::bucket(3 << 20), 4 << 20);
        let b = LeasePool::<u32>::bucket(1 << 20);
        // Two builds in flight (two lists): neither finds a spare, both make
        // their own.
        assert_eq!(pool.take(b), None);
        assert_eq!(pool.take(b), None);
        // The first list is reset: its piece is the next build's.
        assert!(pool.give(b, 1, LEASE_SPARE, 0, 0).is_empty());
        assert_eq!(pool.take(LeasePool::<u32>::bucket(2 << 20)), None, "another size: not that piece");
        assert_eq!(pool.take(b), Some(1));
        assert_eq!(pool.take(b), None, "taken: not handed out again");
        // Past the spare bound a piece given back is let go.
        let big = LEASE_SPARE / 2;
        assert!(pool.give(big, 2, LEASE_SPARE, 0, 0).is_empty());
        assert!(pool.give(big, 3, LEASE_SPARE, 0, 0).is_empty());
        assert_eq!(pool.give(b, 4, LEASE_SPARE, 0, 0), vec![4], "over the spare bound: let go");
        assert_eq!(pool.free_bytes, LEASE_SPARE);
        assert!(pool.take(big).is_some());
        assert_eq!(pool.free_bytes, big);
    }

    /// The lease cap follows the card: the full spare while it is within its
    /// budget (byte for byte the old behaviour), 32 MiB only once it is over.
    #[test]
    fn the_lease_cap_shrinks_only_while_the_card_is_over_its_budget() {
        use super::{LEASE_SPARE, LEASE_TRIM, lease_cap};
        assert_eq!(lease_cap(None), LEASE_SPARE, "no answer: the full cap");
        assert_eq!(lease_cap(Some([8000 << 20, 7999 << 20, 0, 0])), LEASE_SPARE, "under: the full cap");
        assert_eq!(lease_cap(Some([8000 << 20, 8000 << 20, 0, 0])), LEASE_SPARE, "at it: not over");
        assert_eq!(
            lease_cap(Some([8000 << 20, (8000 << 20) + 1, 0, 0])),
            LEASE_TRIM,
            "over by a byte: trimmed"
        );
        assert_eq!(lease_cap(Some([8000 << 20, 9000 << 20, 0, 0])), LEASE_TRIM, "well over: trimmed");
    }

    /// Over the budget the spares stop at [`LEASE_TRIM`], and the trim says
    /// how often it was in force and what it let go: the oldest spares go
    /// first, so the cap holds at the next give, and a piece bigger than the
    /// whole cap brings the pool to empty and is let go itself.
    #[test]
    fn the_trimmed_cap_keeps_the_spares_smaller_and_says_what_it_dropped() {
        use super::{LEASE_SPARE, LEASE_TRIM, LeasePool};
        let mut pool: LeasePool<u32> = LeasePool::new();
        let piece = 16 << 20;
        // 32 MiB fits exactly; the third 16 MiB piece brings the oldest.
        assert!(pool.give(piece, 1, LEASE_TRIM, 0, 0).is_empty());
        assert!(pool.give(piece, 2, LEASE_TRIM, 0, 0).is_empty());
        assert_eq!(pool.give(piece, 3, LEASE_TRIM, 0, 0), vec![1], "over the trimmed cap: the oldest goes");
        assert_eq!(pool.trimmed, 3, "each give under the trim is counted");
        assert_eq!(pool.trimmed_away, 1, "the one it let go");
        assert_eq!(pool.free_bytes, LEASE_TRIM);
        assert_eq!(pool.buckets(), vec![(piece, 2)], "the two newest stay");
        // A piece bigger than the whole cap: the pool empties, and the piece
        // itself is let go too.
        let big = 64 << 20;
        let mut over: LeasePool<u32> = LeasePool::new();
        assert!(over.give(piece, 1, LEASE_TRIM, 0, 0).is_empty());
        assert!(over.give(piece, 2, LEASE_TRIM, 0, 0).is_empty());
        let mut gone = over.give(big, 3, LEASE_TRIM, 0, 0);
        gone.sort_unstable();
        assert_eq!(gone, vec![1, 2, 3], "the spares go first, then the piece itself");
        assert_eq!(over.free_bytes, 0, "the cap holds: nothing left");
        assert_eq!(over.trimmed_away, 3);
        // Within the budget the same pieces fit: the 256 MiB cap is the old
        // path and nothing is counted.
        let mut full: LeasePool<u32> = LeasePool::new();
        assert!(full.give(piece, 1, LEASE_SPARE, 0, 0).is_empty());
        assert!(full.give(piece, 2, LEASE_SPARE, 0, 0).is_empty());
        assert!(full.give(piece, 3, LEASE_SPARE, 0, 0).is_empty(), "the full cap keeps it");
        assert_eq!((full.trimmed, full.trimmed_away), (0, 0), "the full cap counts nothing");
    }

    /// The spare histogram counts the pieces the pool holds by their bucket,
    /// smallest first, and the text after `spare MB` says the same.
    #[test]
    fn the_spare_histogram_counts_pieces_by_bucket() {
        use super::{LEASE_SPARE, LeasePool, spare_text};
        let mut pool: LeasePool<u32> = LeasePool::new();
        for (id, size) in [(64 << 10), (64 << 10), (1 << 20), (4 << 20), (4 << 20)].into_iter().enumerate() {
            assert!(pool.give(size, id as u32, LEASE_SPARE, 0, 0).is_empty());
        }
        assert_eq!(
            pool.buckets(),
            vec![(64 << 10, 2), (1 << 20, 1), (4 << 20, 2)],
            "by bucket, smallest first"
        );
        let _ = pool.take(4 << 20);
        assert_eq!(
            pool.buckets(),
            vec![(64 << 10, 2), (1 << 20, 1), (4 << 20, 1)],
            "a taken piece is not in it"
        );
        assert_eq!(
            spare_text(&pool),
            ", trimmed 0 (0 let go), aged 0 (0 let go), spare buckets 64Kx2 1Mx1 4Mx1",
            "the line says what the pool holds"
        );
    }

    /// `LVINUX_AS_IDLE_SECS` (10 s by default): a spare nobody has taken for
    /// ten seconds is let go at the next give and the newer ones stay; an age
    /// of exactly ten seconds counts, and `0` turns the aging off. Fork
    /// `crates/victory-gpu/src/hwrt.rs:1348-1379`.
    ///
    /// Sabotage: make [`LeasePool::trim_aged`]'s comparison `>` and both
    /// exact-age cases fail — the piece given back at 0 ms is still held at
    /// 10 s, and the one given back at 5 s at 15 s.
    #[test]
    fn a_spare_nobody_takes_for_ten_seconds_is_let_go() {
        use super::{LEASE_SPARE, LeasePool};
        const M: u64 = 1 << 20;
        let mut pool: LeasePool<u32> = LeasePool::new();
        assert!(pool.give(16 * M, 1, LEASE_SPARE, 0, 0).is_empty());
        assert!(pool.give(16 * M, 2, LEASE_SPARE, 5_000, 0).is_empty());
        assert!(pool.give(16 * M, 3, LEASE_SPARE, 9_500, 0).is_empty());
        // At 10 s the first piece is exactly ten seconds old: let go. The
        // ones given back at 5 s and 9.5 s stay, and so does the new piece.
        assert_eq!(pool.give(16 * M, 4, LEASE_SPARE, 10_000, 10_000), vec![1], "the oldest goes");
        assert_eq!((pool.aged, pool.aged_away), (1, 16 * M), "the aging says what it let go");
        assert_eq!(pool.buckets(), vec![(16 * M, 3)], "the newer three stay");
        // At 15 s the piece given back at 5 s is exactly ten seconds old too.
        assert_eq!(
            pool.give(16 * M, 5, LEASE_SPARE, 15_000, 10_000),
            vec![2],
            "the next oldest goes at its ten seconds"
        );
        assert_eq!((pool.aged, pool.aged_away), (2, 32 * M));
        assert_eq!(pool.buckets(), vec![(16 * M, 3)]);
        // 0 is off: however old, a spare stays.
        let mut keep: LeasePool<u32> = LeasePool::new();
        assert!(keep.give(16 * M, 1, LEASE_SPARE, 0, 0).is_empty());
        assert!(keep.give(16 * M, 2, LEASE_SPARE, 1_000_000, 0).is_empty(), "idle 0 keeps it");
        assert_eq!((keep.aged, keep.aged_away), (0, 0), "off: nothing counted");
    }

    #[test]
    fn a_program_is_counted_by_how_many_of_its_loops_were_lifted() {
        let q = |found: [u16; 2], lifted: [u16; 2]| RayQueries { found, lifted, ..Default::default() };
        assert_eq!(lift_class(&RayQueries::default()), None, "no traversal loop: not counted");
        assert_eq!(lift_class(&q([2, 3], [2, 3])), Some(0), "all lifted");
        assert_eq!(lift_class(&q([2, 3], [1, 3])), Some(1), "partly");
        assert_eq!(lift_class(&q([0, 4], [0, 0])), Some(2), "none: the software walk");
    }

    // --- BLAS budget, least recently used out (#3706) ---

    use super::{
        BlasKey, BlasLru, BlasMemory, Ledger, LiveBlas, LruKey, OwnedBuild, OwnedGeometry, apply_key, blas_budget,
        marked, request_keyable, same_request, unchanged_stamps,
    };

    fn blas(dest: u64, flags: u32) -> OwnedBuild {
        OwnedBuild {
            dest_va: dest,
            source_va: dest,
            is_tlas: false,
            is_rehydrate: false,
            flags,
            num_descs: 1,
            instance_descs_va: 0,
            geometries: vec![OwnedGeometry::Aabbs { flags: 0, count: 1, start_address: 0x1000, stride: 24 }],
            postbuild: vec![(0x2000, 0)],
        }
    }

    fn live(keys: &[u64]) -> Vec<LiveBlas> {
        keys.iter().map(|&k| LiveBlas { keys: vec![k], bytes: 100 }).collect()
    }

    fn keys_of(live: &[LiveBlas], picked: Vec<usize>) -> Vec<u64> {
        picked.into_iter().map(|i| live[i].keys[0]).collect()
    }

    /// `LVINUX_SKIP_UNCHANGED_BLAS=1`: a structure is reused only by the very
    /// request it was built from, at the very revisions its inputs were read
    /// at. A copy that moved, or one that cannot give a stamp, rebuilds.
    #[test]
    fn a_structure_is_reused_only_at_the_same_stamps() {
        assert!(unchanged_stamps(&[7, 9], Some(vec![7, 9])), "the same copies, untouched");
        assert!(!unchanged_stamps(&[7, 9], Some(vec![7, 10])), "the second copy moved");
        assert!(!unchanged_stamps(&[7, 9], None), "a copy with no stamp (in place)");
        assert!(!unchanged_stamps(&[7, 9], Some(vec![7])), "a stamp went missing");
        assert!(!unchanged_stamps(&[7, 9], Some(vec![7, 9, 11])), "not the same ranges");
    }

    #[test]
    fn a_build_is_the_same_only_with_the_same_request() {
        let mut a = blas(0xA, 0);
        a.postbuild.clear();
        let mut b = a.clone();
        assert!(same_request(&a, &b));
        b.flags = 1;
        assert!(!same_request(&a, &b), "different build flags");
        b = a.clone();
        b.source_va = 0xB;
        assert!(!same_request(&a, &b), "a different source");
        b = a.clone();
        b.geometries[0] = OwnedGeometry::Aabbs { flags: 0, count: 2, start_address: 0x1000, stride: 24 };
        assert!(!same_request(&a, &b), "different geometry");
        b = a.clone();
        b.geometries.push(OwnedGeometry::Aabbs { flags: 0, count: 1, start_address: 0x2000, stride: 24 });
        assert!(!same_request(&a, &b), "one more geometry");
    }

    /// `LVINUX_SKIP_UNCHANGED_BLAS=1`: a build applies its reuse key only as
    /// its list is submitted, and only while the lookup table still names the
    /// very structure the build was recorded into. A key carried by a
    /// recording the title resets is never applied, and one for a buffer
    /// another recording has since replaced at the address is not either.
    #[test]
    fn a_reuse_key_is_applied_by_submission_and_only_to_its_own_buffer() {
        let key = |dest: u64, stamp: u64| BlasKey {
            request: blas(dest, 0),
            ranges: vec![(0x1000, 24)],
            stamps: vec![stamp],
        };
        let mut lru = BlasLru::new(120);
        // Recorded into a list the title resets: its submission never runs,
        // and nothing was applied.
        assert!(lru.built.is_empty(), "a recording alone installs no key");
        // Submitted with the lookup table still naming the build's buffer:
        // the key is installed.
        apply_key(&mut lru, 0xA, true, LruKey::Set(key(0xA, 7)));
        assert_eq!(lru.built.get(&0xA).map(|k| k.stamps.as_slice()), Some(&[7u64][..]));
        // Another recording allocated a new buffer at the address before
        // this build submitted: this build wrote a buffer that no longer
        // lives there, so its key (`Clear` here) must not touch the entry's
        // key.
        apply_key(&mut lru, 0xA, true, LruKey::Set(key(0xA, 8)));
        apply_key(&mut lru, 0xA, false, LruKey::Clear);
        assert_eq!(lru.built.get(&0xA).map(|k| k.stamps.as_slice()), Some(&[8u64][..]), "another buffer's key stays");
        // Its own submission, with the table naming it, removes the key an
        // earlier build left (an unkeyable request).
        apply_key(&mut lru, 0xA, true, LruKey::Clear);
        assert!(!lru.built.contains_key(&0xA));
        // The switch off: nothing is applied.
        apply_key(&mut lru, 0xA, true, LruKey::Set(key(0xA, 9)));
        apply_key(&mut lru, 0xA, true, LruKey::Off);
        assert_eq!(lru.built.get(&0xA).map(|k| k.stamps.as_slice()), Some(&[9u64][..]), "the off action leaves the key");
    }

    #[test]
    fn only_a_plain_blas_request_is_keyed() {
        let mut b = blas(0xA, 0);
        b.postbuild.clear();
        assert!(request_keyable(&b));
        let mut postbuild = b.clone();
        postbuild.postbuild = vec![(0x2000, 0)];
        assert!(!request_keyable(&postbuild), "the title's postbuild answers are owed every time");
        let mut rehydrate = b.clone();
        rehydrate.is_rehydrate = true;
        assert!(!request_keyable(&rehydrate), "a rehydrate builds a structure that may not be there");
        let mut tlas = b.clone();
        tlas.is_tlas = true;
        assert!(!request_keyable(&tlas));
        let mut refit = b.clone();
        refit.flags = super::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
        refit.source_va = 0xB;
        assert!(!request_keyable(&refit), "a refit from another structure reads that structure too");
        refit.source_va = refit.dest_va;
        assert!(request_keyable(&refit), "in place: its own bytes are keyed");
    }

    // --- idle updatable structures built again without ALLOW_UPDATE ---

    /// `LVINUX_AS_DEMOTE_FRAMES` (300): only a structure whose last build was
    /// updatable or a refit, and whose last request or naming is at least that
    /// old, is due. Sabotage: make the comparison `>` and the exactly-300
    /// cases fail.
    #[test]
    fn an_idle_updatable_blas_is_due_after_its_frames() {
        use super::{ALLOW_UPDATE_BIT, DEMOTE_FRAMES, PERFORM_UPDATE_BIT, PREFER_FAST_TRACE_BIT, demote_due};
        assert_eq!(DEMOTE_FRAMES, 300);
        assert!(demote_due(ALLOW_UPDATE_BIT, 100, 400, 300), "exactly at the threshold");
        assert!(!demote_due(ALLOW_UPDATE_BIT, 101, 400, 300), "one frame short");
        assert!(demote_due(PERFORM_UPDATE_BIT, 0, 300, 300), "a refit's last build");
        assert!(demote_due(ALLOW_UPDATE_BIT | PERFORM_UPDATE_BIT, 0, 300, 300));
        assert!(!demote_due(ALLOW_UPDATE_BIT, 0, 299, 300), "one frame short");
        assert!(!demote_due(0, 0, 10_000, 300), "a static structure is not rebuilt");
        assert!(!demote_due(PREFER_FAST_TRACE_BIT, 0, 10_000, 300), "other flags alone are not updatable");
        assert!(demote_due(ALLOW_UPDATE_BIT, 0, u64::MAX, 300), "a frame counter far ahead");
        assert!(!demote_due(ALLOW_UPDATE_BIT, 400, 100, 300), "a last use ahead of the frame is not 300 old");
    }

    /// [`demote_pick`]: the longest idle first, up to the byte budget, and one
    /// even when it alone is over it. Fork `demote_pick`
    /// (`crates/victory-gpu/src/hwrt.rs:1747-1758`). Sabotage: rank by key
    /// (`sort_unstable_by_key(|&(key, ..)| key)`) and the order becomes
    /// `[1, 3, 7]`; drop the `sum == 0` term and `budget = 0` picks nothing.
    #[test]
    fn the_demote_pick_takes_the_longest_idle_within_its_budget() {
        use super::demote_pick;
        const M: u64 = 1 << 20;
        let idle = vec![(7, 4 * M, 100), (3, 8 * M, 50), (9, 16 * M, 200), (1, M, 100)];
        assert_eq!(demote_pick(idle.clone(), 16 * M), vec![3, 1, 7], "oldest first, 13 MiB; the fourth goes past the budget");
        assert_eq!(demote_pick(idle.clone(), 0), vec![3], "one at least");
        assert_eq!(demote_pick(vec![(5, 1, 50), (2, 1, 50)], 10), vec![2, 5], "same age: by key");
        assert_eq!(demote_pick(Vec::new(), 16 * M), Vec::<u64>::new(), "nothing idle");
    }

    /// The demote's build is the recorded request without the update flags,
    /// from no source, not a rehydrate, with no postbuild answers owed: a
    /// full build into the same destination. Sabotage: leave `ALLOW_UPDATE`
    /// set and the rebuilt buffer keeps the reservation the demote exists to
    /// drop.
    #[test]
    fn a_demoted_recipe_is_the_recorded_request_without_its_update() {
        use super::{ALLOW_UPDATE_BIT, PERFORM_UPDATE_BIT, demoted_recipe};
        let flags = ALLOW_UPDATE_BIT | PERFORM_UPDATE_BIT | 0x40;
        let mut recipe = blas(0xA000, flags);
        recipe.postbuild = vec![(0x2000, 0), (0x3000, 2)];
        recipe.is_rehydrate = true;
        recipe.source_va = 0xA000;
        recipe.instance_descs_va = 0xB000;
        let demoted = demoted_recipe(&recipe);
        assert_eq!(demoted.flags, 0x40, "ALLOW_UPDATE and PERFORM_UPDATE are gone, the rest kept");
        assert_eq!(demoted.source_va, 0, "a full build, not a refit");
        assert!(!demoted.is_rehydrate);
        assert!(demoted.postbuild.is_empty(), "the title's answers are owed to it afresh");
        assert_eq!(demoted.dest_va, 0xA000, "the same destination");
        assert_eq!(demoted.instance_descs_va, 0xB000);
        assert_eq!(demoted.geometries.len(), 1);
        assert_eq!(recipe.flags, flags, "the recorded request is left as it was");
        assert_eq!(recipe.postbuild.len(), 2);
    }

    /// The candidates are the built, keyed, updatable structures idle for
    /// `frames`, longest first, bounded by the input bytes, without the
    /// destinations already queued (`skip`), and each carries its last use
    /// and the key its build recorded (the request and stamps the execution
    /// re-checks under the queue lock before issuing the rebuild). Sabotage:
    /// drop the `skip` filter and `0x1000` comes back; drop the `demote_due`
    /// filter and the static `0x2000` is picked.
    #[test]
    fn the_demote_candidates_are_the_idle_updatable_built_ones() {
        use super::{ALLOW_UPDATE_BIT, DEMOTE_FRAMES, PERFORM_UPDATE_BIT};
        let key = |dest: u64, flags: u32| BlasKey {
            request: blas(dest, flags),
            ranges: vec![(0x1000, 24)],
            stamps: vec![7],
        };
        let mut lru = BlasLru::new(120);
        lru.built.insert(0x1000, key(0x1000, ALLOW_UPDATE_BIT));
        lru.last.insert(0x1000, 0);
        lru.built.insert(0x2000, key(0x2000, 0));
        lru.last.insert(0x2000, 0);
        lru.built.insert(0x3000, key(0x3000, ALLOW_UPDATE_BIT));
        lru.last.insert(0x3000, 250);
        // Built, never asked or named (no `last`: frame 0), a refit's flags.
        lru.built.insert(0x4000, key(0x4000, PERFORM_UPDATE_BIT));
        let skip: HashSet<u64> = [0x1000].into_iter().collect();
        let picked = lru.demote_candidates(300, DEMOTE_FRAMES, 1 << 20, &skip);
        assert_eq!(
            picked.iter().map(|(key, ..)| *key).collect::<Vec<_>>(),
            vec![0x4000],
            "the skipped one, the static one and the one used 50 frames ago are not candidates"
        );
        assert_eq!(picked[0].2.stamps, vec![7], "the key's stamps come with it");
        assert_eq!(picked[0].2.request.dest_va, 0x4000, "and the request its build used");
        assert_eq!(picked[0].1, 0, "and the last use the due test saw");
        // Nothing skipped: the other idle updatable one comes too, and a
        // budget of one structure's bytes admits only the first.
        let picked = lru.demote_candidates(300, DEMOTE_FRAMES, 1 << 20, &HashSet::new());
        assert_eq!(picked.iter().map(|(key, ..)| *key).collect::<Vec<_>>(), vec![0x1000, 0x4000]);
        let picked = lru.demote_candidates(300, DEMOTE_FRAMES, 24, &HashSet::new());
        assert_eq!(picked.iter().map(|(key, ..)| *key).collect::<Vec<_>>(), vec![0x1000], "24 bytes: one");
        // 0x3000 is due once the frame has moved 300 past its last use.
        let picked = lru.demote_candidates(550, DEMOTE_FRAMES, 1 << 20, &HashSet::new());
        assert_eq!(picked.iter().map(|(key, ..)| *key).collect::<Vec<_>>(), vec![0x1000, 0x4000, 0x3000]);
        assert_eq!(picked.iter().map(|(_, last, _)| *last).collect::<Vec<_>>(), vec![0, 0, 250]);
    }

    /// A build that gave a geometry inactive is not kept as a reuse key, even
    /// when everything it did read was keyed: `ranges` omit the refused
    /// geometry's bytes, so a later demote rebuild — preparation run again,
    /// the transient failure gone, the geometry now given — would pass
    /// `unchanged_stamps` over ranges that never held them and replace the
    /// live structure with content the title's last build did not produce,
    /// then clear the key so nothing repairs it. `stamps_of(&[])` is the
    /// vacuous `Some([])` such a key would carry. Sabotage: drop the
    /// `!all_given` guard in [`build_key`] (restore the unconditional store)
    /// and the refused build keeps its vacuous key.
    #[test]
    fn a_build_that_refuses_a_geometry_keeps_no_key() {
        use super::build_key;
        let b = blas(0xA000, 0);
        assert_eq!(
            build_key(true, true, &b, &[]).map(|key| key.stamps),
            Some(Vec::new()),
            "every input accounted for: a key, vacuous over no ranges"
        );
        assert!(build_key(true, false, &b, &[]).is_none(), "a geometry the build gave inactive: no key");
        assert!(build_key(false, true, &b, &[]).is_none(), "a build that cannot be keyed: no key");
        assert!(build_key(false, false, &b, &[]).is_none());
    }

    /// A demote is exact only while the address still holds the build that
    /// was selected and has not been asked for, named, copied or built again
    /// since: the recheck at execution ([`demote_still_exact`]'s decision,
    /// [`demote_unchanged`]) runs after the queue lock that selected it is
    /// released, and the title can record a newer request — or a build can
    /// submit a new key there — in between. Sabotage: make
    /// [`demote_unchanged`] answer `current.is_some()` (drop the `last` and
    /// key comparison) and every refusal below passes.
    #[test]
    fn a_demote_selected_before_a_new_request_or_build_is_not_exact() {
        use super::{ALLOW_UPDATE_BIT, DEMOTE_FRAMES, demote_unchanged, same_key};
        let key = |dest: u64, flags: u32| BlasKey {
            request: blas(dest, flags),
            ranges: vec![(0x1000, 24)],
            stamps: vec![7],
        };
        let mut lru = BlasLru::new(120);
        lru.built.insert(0x9000, key(0x9000, ALLOW_UPDATE_BIT));
        lru.last.insert(0x9000, 0);
        let picked = lru.demote_candidates(300, DEMOTE_FRAMES, 1 << 20, &HashSet::new());
        let (dest, last, selected) = picked[0].clone();
        assert_eq!(dest, 0x9000);
        fn current(lru: &BlasLru, dest: u64) -> Option<(&BlasKey, u64)> {
            lru.built.get(&dest).map(|k| (k, lru.last.get(&dest).copied().unwrap_or(0)))
        }
        assert!(demote_unchanged(&selected, last, current(&lru, dest)), "the selection's own state is exact");
        // Thread B's `asked` at the address: its last use moves, so the
        // rebuild of the selected request must not run.
        lru.asked(&blas(0x9000, ALLOW_UPDATE_BIT), 301);
        assert!(!demote_unchanged(&selected, last, current(&lru, dest)), "asked for since the selection");
        // A newer build submitted there leaves another key, even with the
        // frame unchanged: not the build the demote selected.
        lru.last.insert(0x9000, last);
        lru.built.insert(0x9000, key(0x9000, 0));
        assert!(!demote_unchanged(&selected, last, current(&lru, dest)), "built again since the selection");
        assert!(!same_key(lru.built.get(&0x9000).unwrap(), &selected));
        // Gone (freed, or a build that kept no key): no proof at all.
        lru.built.remove(&0x9000);
        assert!(!demote_unchanged(&selected, last, current(&lru, dest)));
    }

    /// A freed address takes its waiting request and its demote check
    /// together ([`BlasQueue::forget`]): the check must not attach to a later
    /// request that waits at the same address, or taking it hands the stale
    /// check to [`HwRtManager::execute_demotes`], which abandons the title's
    /// own build — one masked frame, or a permanently missing BLAS for a
    /// one-shot streamed request. Sabotage: drop the `self.demotes.retain`
    /// line from [`BlasQueue::forget`] and the freed address's check
    /// survives its request.
    #[test]
    fn a_freed_address_takes_its_waiting_request_and_demote_check() {
        use super::{BlasQueue, CAPS, DemoteCheck};
        use std::collections::HashMap;
        let b = |dest: u64| blas(dest, 0);
        let check = |dest: u64| DemoteCheck {
            last: 7,
            key: BlasKey { request: b(dest), ranges: Vec::new(), stamps: Vec::new() },
        };
        let mut q = BlasQueue { budget: Budget::new(CAPS), waiting: Backlog::new(), demotes: HashMap::new() };
        q.waiting.push(0x1000, b(0x1000), BlasJob::Build, 100);
        q.demotes.insert(0x1000, check(0x1000));
        q.waiting.push(0x2000, b(0x2000), BlasJob::Build, 100);
        q.demotes.insert(0x2000, check(0x2000));
        // The title frees the first address.
        assert_eq!(q.forget(|va| va == 0x1000), 1, "one waiting request removed");
        assert!(!q.waiting.contains(0x1000));
        assert!(!q.demotes.contains_key(&0x1000), "the freed address's demote check went with its request");
        assert!(q.waiting.contains(0x2000), "another address's request stays");
        assert!(q.demotes.contains_key(&0x2000), "and its check");
    }

    // --- batched postbuild size queries ---

    /// [`size_query_runs`]: consecutive entries of one info type whose output
    /// fills one 16-byte staging slot are one call, at most [`SIZE_BATCH`];
    /// anything else starts a new run; with batching off every entry is its
    /// own call. The contract (Microsoft,
    /// *EmitRaytracingAccelerationStructurePostbuildInfo*): a batched call
    /// writes "a contiguous array of NumSourceAccelerationStructures output
    /// structures", one per source in order. Sabotage: drop the
    /// `bytes == SIZE_SLOT` guard and the 8-byte outputs are batched with the
    /// 16-byte ones, so their results would not fill whole slots; change
    /// `end - start < SIZE_BATCH` to `<=` and the 70-entry case yields 33 +
    /// 33 + 4 at the wrong boundaries (32 + 32 + 6).
    #[test]
    fn size_queries_batch_only_consecutive_equal_slots() {
        use super::{SIZE_BATCH, SIZE_SLOT, SizeRun, size_query_runs};
        assert_eq!(SIZE_BATCH, 32);
        assert_eq!(SIZE_SLOT, 16);
        let entry = |info_type: i32, bytes: u64| (info_type, bytes);
        // 70 serialization queries: 32 + 32 + 6.
        let many = vec![entry(2, 16); 70];
        assert_eq!(
            size_query_runs(&many, true),
            vec![SizeRun { first: 0, len: 32 }, SizeRun { first: 32, len: 32 }, SizeRun { first: 64, len: 6 }]
        );
        // A run's destinations are its own consecutive 16-byte slots.
        let runs = size_query_runs(&many, true);
        assert_eq!(runs[1].offset(0), 32 * 16, "the second call starts at the 33rd slot");
        assert_eq!(runs[0].offset(31), 31 * 16);
        assert_eq!(runs[2].entry(5), 69);
        // A type change splits; an 8-byte output is never batched.
        let mixed = vec![entry(2, 16), entry(2, 16), entry(0, 16), entry(2, 8), entry(2, 8), entry(2, 16)];
        assert_eq!(
            size_query_runs(&mixed, true),
            vec![
                SizeRun { first: 0, len: 2 },
                SizeRun { first: 2, len: 1 },
                SizeRun { first: 3, len: 1 },
                SizeRun { first: 4, len: 1 },
                SizeRun { first: 5, len: 1 },
            ]
        );
        // The old path: one run an entry.
        let all = vec![entry(2, 16); 3];
        assert_eq!(
            size_query_runs(&all, false),
            (0..3).map(|first| SizeRun { first, len: 1 }).collect::<Vec<_>>()
        );
        assert!(size_query_runs(&[], true).is_empty());
    }

    /// A batched query's results land in the entries that asked for them,
    /// including a partial last batch and calls that complete in another
    /// order: each call's `DestBuffer` is the run's own first slot and its
    /// sources are its own entries, so the copy back by slot gives every
    /// entry its own answer. Sabotage: make [`SizeRun::offset`] answer
    /// `i * SIZE_SLOT` (drop `first`) and the second call's result lands in
    /// entry 0's slot — which the first call then rewrites — while entry 32's
    /// slot is never written: entry 32 copies the zero it started with.
    #[test]
    fn a_batched_size_query_answers_each_entry_its_own_value() {
        use super::{SIZE_SLOT, size_query_runs};
        let entries: Vec<(i32, u64)> = vec![(2, 16); 33];
        let runs = size_query_runs(&entries, true);
        assert_eq!(runs.len(), 2, "32 + 1: a partial last batch");
        assert_eq!((runs[0].first, runs[0].len), (0, 32));
        assert_eq!((runs[1].first, runs[1].len), (32, 1));
        // What the card writes for a source: its entry number, so a result
        // that lands in another entry's slot is visible as that number.
        let answer = |entry: usize| 0xA000 + entry as u64;
        let mut staging = vec![0u64; entries.len()];
        // The two calls complete in reverse order; each fills its own slots.
        for run in runs.iter().rev() {
            let at = (run.offset(0) / SIZE_SLOT) as usize;
            let sources: Vec<usize> = (run.first..run.first + run.len).collect();
            for (k, &source) in sources.iter().enumerate() {
                staging[at + k] = answer(source);
            }
        }
        // The copy back copies each entry's own slot to its own destination,
        // here in yet another order.
        let mut dest = vec![0u64; entries.len()];
        for slot in (0..entries.len()).rev() {
            dest[slot] = staging[slot];
        }
        for (i, got) in dest.iter().enumerate() {
            assert_eq!(*got, answer(i), "entry {i} copied another entry's result");
        }
    }

    #[test]
    fn readable_bytes_end_at_the_first_page_that_cannot_be_read() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // Three pages reserved, the first two committed.
        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 3 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 2 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        assert_eq!(super::readable_len(base + 100, 3 << 12), (2 << 12) - 100);
        assert_eq!(super::readable_len(base + 100, 50), 50);
        assert!(super::title_readable(base + 4000, 200), "across the first two pages");
        assert!(!super::title_readable(base + (2 << 12) - 8, 16), "into the third");
        assert_eq!(super::readable_len(base + (2 << 12), 16), 0);
        assert_eq!(super::readable_len(u64::MAX, 48), 0, "all ones");
        assert_eq!(super::readable_len(0xFFFF_8000_0000_0000, 48), 0, "the kernel's half");
        assert_eq!(super::readable_len(0x8000_0000_0000_0000, 48), 0, "not canonical");
        // SAFETY: our reservation.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    /// `LVINUX_HW_RT_SOFT_READS`: the decodes from copies give exactly what
    /// the reads in place give for the same bytes (quant24 vertices, a
    /// meshlet index buffer, 16- and 32-bit indices, a transform).
    #[test]
    fn the_decodes_from_copies_give_what_the_reads_in_place_give() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 3 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 3 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        let put = |at: u64, bytes: &[u8]| {
            // SAFETY: the whole reservation is committed and ours.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        };

        // A quant24 buffer: bias [1, 2, 3], swizzle 1, scale [.5, .25, .125];
        // three vertices whose 24-24-16 words give (5, 3, 5), (9, 4, 3) and
        // (1, 2, 3) unswizzled.
        let vb = base + 0x100;
        let mut quant = Vec::new();
        for f in [1.0f32, 2.0, 3.0] {
            quant.extend_from_slice(&f.to_le_bytes());
        }
        quant.extend_from_slice(&1u32.to_le_bytes());
        for f in [0.5f32, 0.25, 0.125, 0.0] {
            quant.extend_from_slice(&f.to_le_bytes());
        }
        for (w0, w1) in [(2052u32, 1_048_576u32), (4104, 0), (0, 0)] {
            quant.extend_from_slice(&w0.to_le_bytes());
            quant.extend_from_slice(&w1.to_le_bytes());
        }
        assert_eq!(quant.len(), 0x20 + 24, "the header and three 8-byte vertices");
        put(vb - 0x20, &quant);
        let mut copied = Vec::new();
        let mut in_place = Vec::new();
        let from_copy = super::decode_title_quant24_vb_read(vb, 3, 8, &mut copied);
        let from_map = super::decode_title_quant24_vb_in_place(vb, 3, 8, &mut in_place);
        assert_eq!(from_copy.flatten(), from_map, "the same answer");
        assert_eq!(copied, in_place, "the same positions, byte for byte");
        assert_eq!(copied.len(), 36);
        let first = from_map.unwrap().4;
        assert_eq!(first, [3.0, 5.0, 5.0], "swizzle 1: [b, c, a]");
        let extrema = from_copy.flatten().unwrap().5;
        assert_eq!(extrema.extent(), [2.0, 2.0, 8.0], "the box of [3,5,5], [4,3,9], [2,3,1]");
        assert_eq!(extrema.max_abs, 9.0, "the 9 in the second vertex's z");

        // A meshlet index buffer: two meshlets (first indices 100 and 200),
        // three triangles decoded of the four packed.
        let mesh = base + 0x600;
        let mut ib = Vec::new();
        for w in [
            2u32, 4, // meshlets, packed triangles
            0, // (bytes 8..12 are not read)
            0, 100, 0, 0, // meshlet 0: first index 100
            0, 200, 0, 0, // meshlet 1: first index 200
            32_896, 2_113_538, 82_435, 0, // the packed triangles
        ] {
            ib.extend_from_slice(&w.to_le_bytes());
        }
        ib.extend((0..203u16).flat_map(|i| i.to_le_bytes()));
        put(mesh, &ib);
        let mut copied = Vec::new();
        let mut in_place = Vec::new();
        let from_copy = super::decode_title_meshlet_ib_read(mesh, 9, 1000, false, false, &mut copied);
        let from_map =
            super::decode_title_meshlet_ib_in_place(mesh, 9, 1000, false, false, &mut in_place);
        assert_eq!(from_copy.flatten(), from_map, "the same answer");
        assert_eq!(copied, in_place, "the same triangles, byte for byte");
        let triangles: Vec<u32> = copied.chunks_exact(2).map(|c| u32::from(u16::from_le_bytes([c[0], c[1]]))).collect();
        assert_eq!(triangles, [100, 101, 102, 202, 200, 201, 103, 104, 105]);

        // The largest index, both ways, 16- and 32-bit.
        let idx16 = base + 0x900;
        put(idx16, &[5u16, 900, 7, 3].iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<_>>());
        let idx32 = base + 0x940;
        put(idx32, &[5u32, 123_456, 7].iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<_>>());
        assert_eq!(super::max_index_read(idx16, 8, 4, true), Some(900));
        assert_eq!(super::max_index_in_place(idx16, 8, 4, true), Some(900));
        assert_eq!(super::max_index_read(idx32, 12, 3, false), Some(123_456));
        assert_eq!(super::max_index_in_place(idx32, 12, 3, false), Some(123_456));
        assert_eq!(super::max_index(idx16, 8, 4, true), Some(900), "the switch's path too");

        // A transform, byte for byte.
        let tx = base + 0x980;
        let tx_bytes: [u8; 48] = (0..48u8).collect::<Vec<_>>().try_into().unwrap();
        put(tx, &tx_bytes);
        assert_eq!(super::transform_read(tx), super::transform_in_place(tx));
        assert_eq!(super::transform_read(tx), Some(tx_bytes));
        assert_eq!(super::transform_bytes(tx), Some(tx_bytes));

        // SAFETY: our reservation.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    /// `LVINUX_HW_RT_SOFT_READS`: a copy refused over a page that is not
    /// there returns `None`, which is what sends the caller to the read in
    /// place; that read decodes the triangle above its readable pages as
    /// degenerate, as before.
    #[test]
    fn a_copy_refused_over_an_absent_page_falls_back_to_the_read_in_place() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // Three pages reserved, the first two committed.
        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 3 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 2 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        // One meshlet whose first vertex index is 4000: the indices its one
        // triangle names run past the second committed page, where the read
        // in place stops (the third page is not there).
        let mesh = base + 0x100;
        let ib: Vec<u8> = [1u32, 1, 0, 0, 4000, 0, 0, 32_896]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        // SAFETY: inside the first committed page.
        unsafe { std::ptr::copy_nonoverlapping(ib.as_ptr(), mesh as *mut u8, ib.len()) };
        let mut copied = Vec::new();
        assert!(
            super::decode_title_meshlet_ib_read(mesh, 3, 5000, false, false, &mut copied).is_none(),
            "the copy crosses into the third page, so it is refused"
        );
        let mut in_place = Vec::new();
        let from_map =
            super::decode_title_meshlet_ib_in_place(mesh, 3, 5000, false, false, &mut in_place);
        assert_eq!(from_map, Some((0, 3, 0, 0)), "the read in place still decodes the triangle");
        assert_eq!(in_place, [0u8; 6], "as degenerate: past its readable pages");
        // SAFETY: our reservation.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    /// `LVINUX_HW_RT_TLAS_FRESH` / `LVINUX_HW_RT_BLAS_FRESH`: with either on,
    /// every build of that kind of address makes a buffer of its own; with
    /// both off the second rebuilds the first in place. The caller passes the
    /// one its kind names as `fresh`; [`reuse_in_place`] treats them alike.
    #[test]
    fn a_fresh_build_of_either_kind_gets_a_buffer_of_its_own() {
        use super::reuse_in_place;
        // Two builds of one address: each may take the buffer already there
        // only when `reuse_in_place` says so; each that may not makes a new
        // buffer (a distinct address).
        let buffers = |fresh: bool, builds: usize| {
            let mut made = Vec::new();
            for build in 0..builds {
                if build == 0 || !reuse_in_place(false, fresh) {
                    made.push(build as u64);
                }
            }
            made
        };
        // The caller picks `fresh` by kind ([`tlas_fresh`]/[`blas_fresh`]);
        // the reuse rule itself is the same for both.
        assert_eq!(buffers(true, 2), vec![0, 1], "two fresh builds (either kind), two buffers");
        assert_eq!(buffers(false, 2), vec![0], "the second rebuilds in place (either kind)");
        assert!(!reuse_in_place(true, false), "a request that must be new is");
    }

    /// `LVINUX_HW_RT_REFIT_BUILT`: a refit may read only a source whose build
    /// was submitted; an unbuilt one is built anew instead.
    #[test]
    fn a_refit_reads_only_a_source_whose_build_was_sent() {
        use super::refit_may_read;
        assert!(!refit_may_read(false, true), "recorded, not sent: built anew instead");
        assert!(refit_may_read(true, true), "sent: a refit may read it");
        assert!(refit_may_read(false, false), "switch off: any source, as before");
        assert!(refit_may_read(true, false));
    }

    #[test]
    fn the_budget_is_a_tenth_of_the_cards_capped_at_1_5_gb() {
        assert_eq!(blas_budget(0), 256 << 20, "unknown: the least");
        assert_eq!(blas_budget(10_000 << 20), 1000 << 20);
        assert_eq!(blas_budget(22_000 << 20), 1536 << 20, "RTX 4090: capped");
    }

    /// Nothing is judged on a frame whose TLASes have not come back: a BLAS
    /// a TLAS in flight may name stays, however old its last known use.
    #[test]
    fn a_blas_a_tlas_in_flight_may_name_is_never_evicted() {
        let mut lru = BlasLru::new(100);
        lru.asked(&blas(0xA, 0), 5);
        let l = live(&[0xA]);
        let stamp = lru.submit(10);
        assert!(lru.victims(300, &l, 1, 8, |_| false).is_empty(), "the TLAS of frame 10 is in flight");
        // It came back naming 0xA: used at 10.
        lru.complete(stamp, [0xA]);
        let stamp2 = lru.submit(100);
        assert!(lru.victims(300, &l, 1, 8, |_| false).is_empty(), "horizon 100: used at 10, kept 100 frames");
        lru.complete(stamp2, []);
        assert_eq!(keys_of(&l, lru.victims(300, &l, 1, 8, |_| false)), vec![0xA], "all back, unused since 10");
        // One whose list was never reset stops holding the judgement back.
        let mut lru = BlasLru::new(100);
        lru.asked(&blas(0xA, 0), 5);
        let _lost = lru.submit(10);
        assert!(lru.victims(500, &l, 1, 8, |_| false).is_empty());
        assert_eq!(lru.victims(10 + super::FEEDBACK_LOST_FRAMES, &l, 1, 8, |_| false).len(), 1);
    }

    #[test]
    fn the_least_recently_named_go_first_and_only_as_many_as_needed() {
        let mut lru = BlasLru::new(10);
        for (k, f) in [(0xA, 50), (0xB, 20), (0xC, 30), (0xD, 95)] {
            lru.asked(&blas(k, 0), f);
        }
        let l = live(&[0xA, 0xB, 0xC, 0xD]);
        assert_eq!(keys_of(&l, lru.victims(100, &l, 250, 8, |_| false)), vec![0xB, 0xC, 0xA], "oldest first; 0xD too recent");
        assert_eq!(keys_of(&l, lru.victims(100, &l, 150, 8, |_| false)), vec![0xB, 0xC], "enough bytes");
        assert_eq!(keys_of(&l, lru.victims(100, &l, 1000, 1, |_| false)), vec![0xB], "at most one");
        assert_eq!(keys_of(&l, lru.victims(100, &l, 1000, 8, |k| k == 0xB)), vec![0xC, 0xA], "one waiting stays");
        // A mark of use moves one to the back.
        let s = lru.submit(95);
        lru.complete(s, [0xB]);
        assert_eq!(keys_of(&l, lru.victims(100, &l, 1000, 8, |_| false)), vec![0xC, 0xA]);
        // One with no request to build it from again never goes.
        let mut l2 = live(&[0xE]);
        l2[0].keys.push(0xC);
        assert!(lru.victims(100, &l2, 1000, 8, |_| false).is_empty(), "0xE has no request");
    }

    /// `LVINUX_HW_RT_CONTENT_SKIP=1`: a top level left in place uploads no
    /// table and reads back no marks, so it names the BLASes of its last
    /// table again every frame — as a completed pass would — and they do not
    /// age out of the LRU while every frame still traces them.
    #[test]
    fn a_top_level_left_in_place_keeps_naming_its_blases() {
        let mut lru = BlasLru::new(10);
        lru.asked(&blas(0xA, 0), 50);
        let l = live(&[0xA]);
        // Ten frames on with no marks: past the keep window.
        assert_eq!(keys_of(&l, lru.victims(61, &l, 1, 8, |_| false)), vec![0xA]);
        // The same structure, left in place, names it at 90: still in use at
        // the horizon of 99.
        lru.named(90, [0xA]);
        assert!(lru.victims(99, &l, 1, 8, |_| false).is_empty(), "named again at 90");
        assert_eq!(keys_of(&l, lru.victims(101, &l, 1, 8, |_| false)), vec![0xA], "and only until 100");
        // One evicted and then named by a kept top level is queued to be
        // built again, as a completed pass queues it.
        let mut lru = BlasLru::new(10);
        lru.asked(&blas(0xB, 0), 5);
        lru.evict(0xB);
        lru.named(20, [0xB, 0]);
        let wanted = lru.take_wanted();
        assert_eq!(wanted.len(), 1, "named and evicted: one to build again (and 0 is no key)");
        assert_eq!(wanted[0].0, 0xB);
    }

    /// `LVINUX_HW_RT_CONTENT_SKIP=1` with `LVINUX_HW_RT_FEEDBACK_STRIDE=1`: a
    /// frame that samples no feedback (three of four) still submits a table
    /// that knows the keys its instances resolve through, and a top level left
    /// in place names those at every freeze. The test above calls
    /// [`BlasLru::named`] itself, so it cannot see a freeze naming the empty
    /// `active_slots` of an unsampled table.
    ///
    /// Sabotage: name from `refs.active_slots` (the pre-fix source) instead of
    /// `refs.keys`, and the freeze's assertion fails with `[]` against the
    /// three submit keys.
    #[test]
    fn a_freeze_on_an_unsampled_build_names_the_submit_keys() {
        // The shape `fill_blas_table(want_feedback = false)` uploads: ready
        // entries only, no `[c_va, 0]` dummies, no slots for `Feedback` (no
        // mark is written) — and, as submitted, the keys it names.
        let submit = [(0x8u64, 0x1000u64), (0x9, 0x2000), (0xA, 0x3000)];
        let (entries, named) = table_entries(4096, &submit, &HashSet::new());
        let refs = super::BlasRefs {
            held: Vec::new(),
            memory: Vec::new(),
            cap: entries.len(),
            active_slots: Vec::new(),
            keys: named.iter().map(|&i| submit[i].0).collect(),
        };
        assert!(refs.active_slots.is_empty(), "an unsampled table writes no marks: no slots");
        assert_eq!(refs.keys, vec![0x8, 0x9, 0xA], "the submit-time table names every live key");

        // Those keys were last named at 0; by 20 they are past the keep
        // window on their own.
        let mut lru = BlasLru::new(10);
        for &key in &[0x8u64, 0x9, 0xA] {
            lru.asked(&blas(key, 0), 0);
        }
        let l = live(&[0x8, 0x9, 0xA]);
        assert_eq!(
            keys_of(&l, lru.victims(20, &l, u64::MAX, 8, |_| false)).len(),
            3,
            "unnamed since 0: all past the window"
        );
        // The structure left in place at 100 names them again, as a completed
        // feedback pass would.
        super::name_kept_top_level(&mut lru, 100, &refs);
        let mut named_at_100: Vec<u64> = Vec::new();
        for (&key, &frame) in lru.last.iter() {
            if frame == 100 {
                named_at_100.push(key);
            }
        }
        named_at_100.sort_unstable();
        assert_eq!(named_at_100, vec![0x8, 0x9, 0xA], "the freeze names the submit keys, not an empty set");
        // Protected through the window, evictable past it.
        assert!(lru.victims(109, &l, u64::MAX, 8, |_| false).is_empty(), "named at 100: kept through 110");
        assert_eq!(
            keys_of(&l, lru.victims(111, &l, u64::MAX, 8, |_| false)).len(),
            3,
            "past it they go, as any unnamed entry does"
        );
    }

    /// Bytes stay counted (pinned) while the lookup table, a TLAS or a list
    /// in flight holds them, and freed only once the last holder is let go
    /// past its fence.
    #[test]
    fn memory_is_counted_freed_only_past_the_last_fence() {
        let ledger: &'static Ledger = Box::leak(Box::default());
        let memory = std::sync::Arc::new(BlasMemory::new(4096, ledger));
        let in_tlas = memory.clone();
        assert_eq!(ledger.alive.load(super::Ordering::Relaxed), 4096);
        memory.evicted.store(true, super::Ordering::Relaxed);
        // Out of the lookup table: retired with its buffer (here, a list of
        // what waits for the fences).
        let mut retired = vec![memory];
        drop(in_tlas);
        assert_eq!(ledger.freed.load(super::Ordering::Relaxed), 0, "still retired, under a fence");
        assert_eq!(ledger.alive.load(super::Ordering::Relaxed), 4096);
        retired.clear();
        assert_eq!(ledger.alive.load(super::Ordering::Relaxed), 0);
        assert_eq!(ledger.freed.load(super::Ordering::Relaxed), 4096);
        assert_eq!(ledger.freed_evicted.load(super::Ordering::Relaxed), 4096);
        // The other way round: the fence passes first, a TLAS holds it on.
        let memory = std::sync::Arc::new(BlasMemory::new(512, ledger));
        let in_tlas = memory.clone();
        drop(memory);
        assert_eq!(ledger.freed.load(super::Ordering::Relaxed), 4096, "the TLAS still holds it");
        drop(in_tlas);
        assert_eq!(ledger.freed.load(super::Ordering::Relaxed), 4096 + 512);
        assert_eq!(ledger.freed_evicted.load(super::Ordering::Relaxed), 4096, "not evicted");
    }

    /// The plan's §5.2: the bytes the line has always printed stay the BLAS
    /// total, and the per-kind split adds the counts and the TLAS side.
    #[test]
    fn the_ledger_splits_freed_counts_and_bytes_by_kind() {
        use super::AsKind;
        let ledger: &'static Ledger = Box::leak(Box::default());
        drop(BlasMemory::new(4096, ledger));
        assert_eq!(ledger.freed.load(super::Ordering::Relaxed), 4096, "the old BLAS byte figure");
        assert_eq!(ledger.freed_n[0].load(super::Ordering::Relaxed), 1, "one BLAS freed");
        assert_eq!(ledger.freed_bytes[0].load(super::Ordering::Relaxed), 4096);
        assert_eq!(ledger.freed_n[1].load(super::Ordering::Relaxed), 0, "no TLAS yet");
        assert_eq!(ledger.freed_bytes[1].load(super::Ordering::Relaxed), 0);
        ledger.note_freed(AsKind::Tlas, 8192);
        assert_eq!(ledger.freed_n[1].load(super::Ordering::Relaxed), 1, "one TLAS freed");
        assert_eq!(ledger.freed_bytes[1].load(super::Ordering::Relaxed), 8192);
        assert_eq!(ledger.freed.load(super::Ordering::Relaxed), 4096, "TLAS bytes are not the BLAS figure");
        ledger.note_freed(AsKind::Blas, 1024);
        assert_eq!(ledger.freed_n[0].load(super::Ordering::Relaxed), 2);
        assert_eq!(ledger.freed_bytes[0].load(super::Ordering::Relaxed), 5120);
        assert_eq!(ledger.freed.load(super::Ordering::Relaxed), 5120, "BLAS bytes stay the figure");
    }

    /// The §5.4 threshold: run #5's TLAS churn alone ran at 60.1 a second, so
    /// 64 is the line between a scene's mapping pressure and a quiet second.
    #[test]
    fn the_mapping_burst_threshold_sits_above_the_measured_scene_rate() {
        use super::{MAPPING_BURST_LEAST, mapping_burst_wanted};
        assert_eq!(MAPPING_BURST_LEAST, 64, "the chosen threshold");
        assert!(!mapping_burst_wanted(0), "an idle second says nothing");
        assert!(!mapping_burst_wanted(60), "run #5's average alone is below it");
        assert!(!mapping_burst_wanted(63));
        assert!(mapping_burst_wanted(64), "at the threshold the line is made");
        assert!(mapping_burst_wanted(1000));
    }

    /// The window's ends are written from the Unix epoch in UTC, so a line
    /// can be matched to `journalctl -k --utc` by eye.
    #[test]
    fn the_mapping_burst_window_is_written_in_utc() {
        use super::utc_text;
        assert_eq!(utc_text(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc_text(1_796_644_106_512), "2026-12-07T11:48:26.512Z");
        assert_eq!(utc_text(1_709_210_096_789), "2024-02-29T12:34:56.789Z", "a leap day");
        assert_eq!(utc_text(946_684_799_999), "1999-12-31T23:59:59.999Z");
    }

    #[test]
    fn the_mapping_burst_line_names_its_window_and_the_as_split() {
        use super::{BurstTotals, burst_since, mapping_burst_text};
        let d = BurstTotals {
            made_n: 61,
            made_bytes: 12 << 20,
            as_made: [[40, 1 << 20], [20, 8 << 20]],
            reused: [0, 3],
            host_n: 9,
            host_bytes: 3 << 20,
        };
        let elapsed = std::time::Duration::from_millis(1010);
        let text = mapping_burst_text(&d, elapsed, 1_796_644_106_512, 1_796_644_107_522, true);
        assert_eq!(
            text,
            "mapping burst: 70 committed buffers, 15 MB in the last 1.01 s, window \
             2026-12-07T11:48:26.512Z to 2026-12-07T11:48:27.522Z UTC (AS TLAS 20 made (8 MB), 3 reused; \
             AS BLAS 40 made (1 MB), 0 reused; other hwrt buffers 1 made (3 MB); host buffers 9 made (3 MB))"
        );
        // With the pool off there are no reuses to name.
        let text = mapping_burst_text(&d, elapsed, 1_796_644_106_512, 1_796_644_107_522, false);
        assert_eq!(
            text,
            "mapping burst: 70 committed buffers, 15 MB in the last 1.01 s, window \
             2026-12-07T11:48:26.512Z to 2026-12-07T11:48:27.522Z UTC (AS TLAS 20 made (8 MB); \
             AS BLAS 40 made (1 MB); other hwrt buffers 1 made (3 MB); host buffers 9 made (3 MB))"
        );
        // One tick's difference: every counter, the per-kind pairs included.
        let before = BurstTotals {
            made_n: 10,
            made_bytes: 2 << 20,
            as_made: [[2, 512 << 10], [1, 1 << 20]],
            reused: [1, 2],
            host_n: 4,
            host_bytes: 1 << 20,
        };
        let mut now = before;
        now.made_n += 61;
        now.made_bytes += 12 << 20;
        now.as_made[0][0] += 40;
        now.as_made[0][1] += 1 << 20;
        now.as_made[1][0] += 20;
        now.as_made[1][1] += 8 << 20;
        now.reused[1] += 3;
        now.host_n += 9;
        now.host_bytes += 3 << 20;
        assert_eq!(burst_since(&now, &before), d, "the delta is the line's input");
    }

    #[test]
    fn an_evicted_blas_named_again_is_built_again_from_the_titles_last_request() {
        let update = super::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
        let mut lru = BlasLru::new(10);
        lru.asked(&blas(0xA, 0), 1);
        // A refit later: its geometries are the newest.
        let mut refit = blas(0xA, update | 4);
        refit.geometries = vec![OwnedGeometry::Aabbs { flags: 0, count: 2, start_address: 0x3000, stride: 24 }];
        lru.asked(&refit, 2);
        lru.evict(0xA);
        assert!(lru.take_wanted().is_empty(), "not named");
        // The card marks the slot of 0xA (the table lists it masked).
        let slots = [0, 0xA, 0xB, 0];
        let s = lru.submit(50);
        lru.complete(s, marked(&[0, s, s.wrapping_sub(1), s], s, &slots));
        let wanted = lru.take_wanted();
        assert_eq!(wanted.len(), 1);
        let (key, r) = &wanted[0];
        assert_eq!(*key, 0xA);
        assert_eq!(r.flags, 4, "a full build, not an update");
        assert_eq!(r.source_va, 0);
        assert!(r.postbuild.is_empty(), "the title reads no postbuild of ours");
        assert!(matches!(r.geometries[0], OwnedGeometry::Aabbs { count: 2, start_address: 0x3000, .. }));
        assert!(lru.rebuilding.contains(&0xA));
        // Its build goes through the frame's budget like any other.
        let mut backlog = Backlog::new();
        backlog.push(*key, r.clone(), BlasJob::Build, 48);
        let mut budget = Budget::new(SMALL);
        budget.roll(51);
        assert_eq!(backlog.take(&mut budget).len(), 1);
        // The title asking for it itself first replaces what was evicted.
        lru.evict(0xA);
        lru.asked(&blas(0xA, 0), 60);
        let s = lru.submit(61);
        lru.complete(s, [0xA]);
        assert!(lru.take_wanted().is_empty(), "the title's own build, nothing to build again");
        // Freed by the title: forgotten.
        lru.evict(0xA);
        lru.forget(|k| k == 0xA);
        let s = lru.submit(70);
        lru.complete(s, [0xA]);
        assert!(lru.take_wanted().is_empty());
    }

    #[test]
    fn a_copy_is_built_again_from_its_sources_request() {
        let mut lru = BlasLru::new(10);
        lru.asked(&blas(0xA, 0), 1);
        lru.copied(0xC, 0xA, 2);
        lru.evict(0xC);
        let s = lru.submit(3);
        lru.complete(s, [0xC]);
        let wanted = lru.take_wanted();
        assert_eq!(wanted.len(), 1);
        assert_eq!(wanted[0].1.dest_va, 0xC);
    }

    /// `LVINUX_HW_RT_DRAIN` / `LVINUX_HW_RT_LATE_READ`: exactly `1` turns a
    /// switch here on; unset, `0` and anything else leave it off.
    #[test]
    fn a_switch_here_is_on_only_for_exactly_one() {
        use std::ffi::OsStr;
        assert!(!super::switched_on(None), "unset");
        for value in ["0", "true", "yes", "01", " 1", "1 ", "2", ""] {
            assert!(!super::switched_on(Some(OsStr::new(value))), "{value:?}");
        }
        assert!(super::switched_on(Some(OsStr::new("1"))), "1");
    }

    /// `LVINUX_HW_RT_DRAIN`: the geometries whose translation reads title
    /// memory — quant24 vertices, meshlet indices, a plain index buffer's
    /// hint — are the ones the drain comes before.
    #[test]
    fn a_geometry_that_reads_title_content_is_the_one_drained() {
        use super::{TITLE_MESHLET_IFMT, TITLE_QUANT24_VFMT, reads_title_content};
        assert!(reads_title_content(TITLE_QUANT24_VFMT, 0, 0), "quant24 vertices");
        assert!(reads_title_content(0, TITLE_MESHLET_IFMT, 0), "meshlet indices");
        assert!(reads_title_content(0, 0, 0x1000), "a plain index buffer's hint");
        assert!(reads_title_content(TITLE_QUANT24_VFMT, TITLE_MESHLET_IFMT, 0), "both");
        assert!(!reads_title_content(0, 0, 0), "no buffer read: not waited for");
    }

    /// `LVINUX_HW_RT_LATE_READ`: with the switch on, a quant24 vertex buffer
    /// and a meshlet index buffer are not read at translation — their regions
    /// are reserved from the title's counts and zeroed — and the fill that
    /// runs as the list is submitted writes what the translation-time decode
    /// would have. A meshlet buffer with fewer packed triangles than the
    /// count asks for keeps the rest `0,0,0`, and a region whose title memory
    /// cannot be read stays zeroed rather than the geometry being left out.
    #[test]
    fn a_late_read_fills_what_the_translation_time_decode_gives() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: the two names are read by this module's switches alone and
        // no other test asks for them; the values are set before the switches
        // cache (their first read is below).
        unsafe {
            std::env::set_var("LVINUX_HW_RT_LATE_READ", "1");
            std::env::set_var("LVINUX_HW_RT_DRAIN", "1");
        }
        assert!(super::late_read(), "LVINUX_HW_RT_LATE_READ=1");
        assert!(super::drain_wanted(), "LVINUX_HW_RT_DRAIN=1");

        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 3 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 3 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        let put = |at: u64, bytes: &[u8]| {
            // SAFETY: the whole reservation is committed and ours.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        };

        // The quant24 buffer of `the_decodes_from_copies_give_...`: bias
        // [1, 2, 3], swizzle 1, scale [.5, .25, .125], three vertices.
        let vb = base + 0x100;
        let mut quant = Vec::new();
        for f in [1.0f32, 2.0, 3.0] {
            quant.extend_from_slice(&f.to_le_bytes());
        }
        quant.extend_from_slice(&1u32.to_le_bytes());
        for f in [0.5f32, 0.25, 0.125, 0.0] {
            quant.extend_from_slice(&f.to_le_bytes());
        }
        for (w0, w1) in [(2052u32, 1_048_576u32), (4104, 0), (0, 0)] {
            quant.extend_from_slice(&w0.to_le_bytes());
            quant.extend_from_slice(&w1.to_le_bytes());
        }
        put(vb - 0x20, &quant);
        let mut stage = Vec::new();
        let (off, fill) = super::stage_quant24_late(&mut stage, vb, 3, 8).expect("reserved");
        assert_eq!(off, 0);
        assert_eq!(stage.len(), 36, "three vertices of 12 bytes, from the count alone");
        assert!(stage.iter().all(|&b| b == 0), "nothing read at translation");
        let mut upload = stage.clone();
        // SAFETY: the reserved region is inside `upload`.
        unsafe { fill.fill(upload.as_mut_ptr()) };
        let mut direct = Vec::new();
        super::decode_title_quant24_vb(vb, 3, 8, &mut direct).expect("decoded");
        assert_eq!(direct.len(), 36);
        assert_eq!(upload, direct, "the fill gives the decode's bytes, byte for byte");

        // Two meshlets, two packed triangles of the three the count asks for:
        // the third keeps its reserved 0,0,0.
        let mesh = base + 0x600;
        let mut ib = Vec::new();
        for w in [2u32, 2, 0, 0, 100, 0, 0, 0, 200, 0, 0, 32_896, 2_113_538] {
            ib.extend_from_slice(&w.to_le_bytes());
        }
        ib.extend((0..203u16).flat_map(|i| i.to_le_bytes()));
        put(mesh, &ib);
        let mut stage = Vec::new();
        let (off, fill) =
            super::stage_meshlet_late(&mut stage, mesh, 9, 1000, false, false).expect("reserved");
        assert_eq!(off, 0);
        assert_eq!(stage.len(), 18, "three triangles of 6 bytes, from the count alone");
        assert!(stage.iter().all(|&b| b == 0), "nothing read at translation");
        let mut upload = stage.clone();
        // SAFETY: the reserved region is inside `upload`.
        unsafe { fill.fill(upload.as_mut_ptr()) };
        let mut direct = Vec::new();
        super::decode_title_meshlet_ib(mesh, 9, 1000, false, false, &mut direct).expect("decoded");
        assert_eq!(direct.len(), 12, "two packed triangles of the three asked for");
        assert_eq!(&upload[..12], direct.as_slice(), "the fill gives the decode's triangles");
        assert_eq!(&upload[12..], &[0u8; 6], "the triangle past the packed count stays 0,0,0");

        // A title buffer whose page is not there: the region stays as it was
        // reserved (zeros), every vertex at the origin.
        // SAFETY: plain reservation, freed below; nothing is committed.
        let gone = unsafe { VirtualAlloc(std::ptr::null(), 1 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(gone, 0);
        let mut stage = Vec::new();
        let (_, fill) = super::stage_quant24_late(&mut stage, gone + 0x100, 3, 8).expect("reserved");
        let mut upload = stage.clone();
        // SAFETY: the reserved region is inside `upload`.
        unsafe { fill.fill(upload.as_mut_ptr()) };
        assert_eq!(upload, vec![0u8; 36], "unreadable title memory: the vertices stay 0,0,0");

        // SAFETY: our reservations.
        unsafe {
            VirtualFree(base as _, 0, MEM_RELEASE);
            VirtualFree(gone as _, 0, MEM_RELEASE);
        }
    }

    /// A structural count is a title number, not a promise. Above the bound
    /// the decoding path refuses, the late reservation is refused too, and
    /// the stage is left untouched.
    #[test]
    fn a_late_read_refuses_a_count_above_the_sanitise_cap() {
        let cap = super::SANITIZE_MOST;

        let mut stage = Vec::new();
        assert!(
            super::stage_quant24_late(&mut stage, 0x1000, cap + 1, 8).is_none(),
            "one vertex past the cap"
        );
        assert!(stage.is_empty(), "a refused count reserves nothing");
        assert!(super::stage_quant24_late(&mut stage, 0x1000, cap, 8).is_some(), "at the cap");
        assert_eq!(stage.len(), cap as usize * 12);

        let mut stage = Vec::new();
        assert!(
            super::stage_meshlet_late(&mut stage, 0x2000, cap * 3 + 3, 1000, false, false).is_none(),
            "one triangle past the cap"
        );
        assert!(stage.is_empty(), "a refused count reserves nothing");
        assert!(
            super::stage_meshlet_late(&mut stage, 0x2000, cap * 3, 1000, false, false).is_some(),
            "at the cap"
        );
        assert_eq!(stage.len(), cap as usize * 6);
    }

    /// The reservation is fallible: bytes that cannot be allocated answer
    /// `None` and leave the stage untouched, rather than aborting on a bogus
    /// title count; a normal reservation still lands at its aligned offset.
    #[test]
    fn a_reservation_that_cannot_be_made_is_refused() {
        let mut stage = Vec::new();
        assert!(super::reserve_stage(&mut stage, u64::MAX / 2).is_none(), "half the address space");
        assert!(stage.is_empty(), "a refused reservation leaves the stage untouched");

        assert_eq!(super::reserve_stage(&mut stage, 24), Some(0), "an empty stage reserves at its start");
        assert_eq!(stage.len(), 24);
        assert_eq!(super::reserve_stage(&mut stage, 8), Some(32), "the next reservation is 16-byte aligned");
        assert_eq!(stage.len(), 40, "8 bytes of padding and the 8 reserved");
        assert!(stage.iter().all(|&b| b == 0), "reserved bytes are zeroed");
    }

    /// `LVINUX_HW_RT_MESHLET_CHECK`: a decode found in the cache is used only
    /// while title memory holds the bytes it was decoded from. The 16-byte
    /// header is looked at every frame (a reused address is caught at once),
    /// and the full stamp when due.
    #[test]
    fn a_cached_meshlet_decode_is_refused_when_its_title_bytes_change() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 1 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 1 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        let at = base + 0x100;
        let put = |bytes: &[u8]| {
            // SAFETY: the whole page is committed and ours.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        };

        // What a decode read: a 16-byte header and a body behind it.
        let first: [u8; 16] = core::array::from_fn(|i| i as u8);
        let mut source = first.to_vec();
        source.extend_from_slice(&[7u8; 48]);
        put(&source);
        let head16 = super::title_bytes_fixed::<16>(at).expect("the header");
        let stamp = super::stamp_of([&source[..]]);
        assert!(super::meshlet_entry_still(&head16, Some(head16), false, None, stamp), "the same bytes");
        assert!(
            super::meshlet_entry_still(
                &head16,
                super::title_bytes_fixed::<16>(at),
                true,
                super::meshlet_stamp(at, source.len() as u64),
                stamp
            ),
            "the full stamp matches when due"
        );

        // The title's allocator gives the address to another mesh: the
        // header differs, and the cached decode is refused before the body
        // is looked at.
        let mut changed_header = first;
        changed_header[4] = changed_header[4].wrapping_add(1);
        let mut other = changed_header.to_vec();
        other.extend_from_slice(&[9u8; 48]);
        put(&other);
        assert!(
            !super::meshlet_entry_still(
                &head16,
                super::title_bytes_fixed::<16>(at),
                false,
                None,
                stamp
            ),
            "a changed header at the same VA is refused"
        );

        // The same header, other bytes: caught when the full check is due.
        put(&source);
        let mut changed_body = source.clone();
        changed_body[20] ^= 0x40;
        put(&changed_body);
        assert!(
            !super::meshlet_entry_still(
                &head16,
                super::title_bytes_fixed::<16>(at),
                true,
                super::meshlet_stamp(at, source.len() as u64),
                stamp
            ),
            "a changed body is refused by the full stamp"
        );
        assert!(
            super::meshlet_entry_still(
                &head16,
                super::title_bytes_fixed::<16>(at),
                false,
                None,
                stamp
            ),
            "the header alone is trusted until the full check is due"
        );
        assert!(!super::meshlet_entry_still(&head16, None, false, None, stamp), "an unreadable header is refused");

        // SAFETY: our reservation.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    /// A refit's topology carries the meshlet bytes' stamp: the same address
    /// with other bytes is another topology, built again. A late fill that
    /// gives no stamp (unreadable) forces a build rather than trusting a
    /// stale address.
    #[test]
    fn a_refit_topology_differs_when_the_bytes_at_the_same_address_do() {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let va = 0x1_0000;
        assert_eq!(super::refit_topology(true, va, 0), va, "without a stamp: the title's address, as before");
        assert_eq!(super::refit_topology(false, va, 7), 0, "no index buffer: no topology");
        let one = super::stamp_of([&b"one mesh"[..]]);
        let two = super::stamp_of([&b"two mesh"[..]]);
        assert_ne!(one, two);
        assert_ne!(
            super::refit_topology(true, va, one),
            super::refit_topology(true, va, two),
            "same address, other bytes: built again, not refitted"
        );
        assert_eq!(super::late_topology(va, one), Some(super::refit_topology(true, va, one)));
        assert_eq!(super::late_topology(va, 0), None, "a fill that gave no stamp forces a build");

        // The real late-read path: stage a meshlet buffer, fill it as the
        // list is submitted, and write it anew at the same address.
        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 1 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 1 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        let mesh = base + 0x600;
        let put = |bytes: &[u8]| {
            // SAFETY: the whole page is committed and ours.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), mesh as *mut u8, bytes.len()) };
        };
        let mut ib = Vec::new();
        for w in [2u32, 2, 0, 0, 100, 0, 0, 0, 200, 0, 0, 32_896, 2_113_538] {
            ib.extend_from_slice(&w.to_le_bytes());
        }
        ib.extend((0..203u16).flat_map(|i| i.to_le_bytes()));
        put(&ib);
        let fill_stamp = |stage: &mut Vec<u8>| {
            let (_, fill) =
                super::stage_meshlet_late(stage, mesh, 9, 1000, false, true).expect("reserved");
            let slot = fill.stamp.clone().expect("a stamp slot");
            let mut upload = stage.clone();
            // SAFETY: the reserved region is inside `upload`.
            unsafe { fill.fill(upload.as_mut_ptr()) };
            slot.load(Ordering::Relaxed)
        };
        let mut stage = Vec::new();
        let first_stamp = fill_stamp(&mut stage);
        assert_ne!(first_stamp, 0, "the fill stamped the bytes it read");
        assert_eq!(
            super::late_topology(mesh, first_stamp),
            Some(super::refit_topology(true, mesh, first_stamp))
        );

        // The title writes the buffer again at the same address (the first
        // vertex index's bytes): another stamp, another topology.
        let mut changed = ib.clone();
        changed[52] ^= 0x01;
        put(&changed);
        let mut stage = Vec::new();
        let second_stamp = fill_stamp(&mut stage);
        assert_ne!(second_stamp, 0, "the second fill stamped its bytes");
        assert_ne!(first_stamp, second_stamp, "same address, other bytes: another stamp");
        assert_ne!(
            super::late_topology(mesh, first_stamp),
            super::late_topology(mesh, second_stamp),
            "another topology: built, not refitted"
        );

        // Title memory gone: the fill gives no stamp, which forces a build.
        // SAFETY: plain reservation, freed below; nothing is committed.
        let gone = unsafe { VirtualAlloc(std::ptr::null(), 1 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(gone, 0);
        let mut stage = Vec::new();
        let (_, fill) =
            super::stage_meshlet_late(&mut stage, gone + 0x100, 9, 1000, false, true).expect("reserved");
        let slot = fill.stamp.clone().expect("a stamp slot");
        let mut upload = stage.clone();
        // SAFETY: the reserved region is inside `upload`.
        unsafe { fill.fill(upload.as_mut_ptr()) };
        assert_eq!(slot.load(Ordering::Relaxed), 0, "unreadable: no stamp");
        assert_eq!(super::late_topology(gone + 0x100, 0), None, "no stamp: a build is forced");

        // SAFETY: our reservations.
        unsafe {
            VirtualFree(base as _, 0, MEM_RELEASE);
            VirtualFree(gone as _, 0, MEM_RELEASE);
        }
    }

    /// `LVINUX_HW_RT_TX_MISSING_OUT`: a geometry whose transform could not be
    /// read is given inactive in its place (`None`; the caller pushes
    /// `inactive_geometry`), not built with the identity at the origin of its
    /// BLAS. With the switch off, the identity `0`, as before.
    #[test]
    fn a_geometry_whose_transform_cannot_be_read_is_given_inactive() {
        assert_eq!(super::missing_transform_out(true), None, "switch on: inactive in its place");
        assert_eq!(super::missing_transform_out(false), Some(0), "switch off: the identity, as before");
    }

    /// The artefact counters move only on their evidence: a cached decode
    /// refused revalidation, and a refit refused because the same index
    /// buffer address holds other bytes. A passing check and a different
    /// address leave them.
    #[test]
    fn the_artefact_counters_move_only_on_their_evidence() {
        use std::sync::atomic::Ordering;
        let refused = || super::SANITY[8].load(Ordering::Relaxed);
        let refits = || super::SANITY[9].load(Ordering::Relaxed);

        let head16: [u8; 16] = core::array::from_fn(|i| i as u8);
        let stamp = super::stamp_of([&head16[..]]);
        let before = refused();
        assert!(
            super::meshlet_entry_counted(&head16, Some(head16), true, Some(stamp), stamp),
            "the same bytes"
        );
        assert_eq!(refused(), before, "a passing revalidation is not refused");
        assert!(
            !super::meshlet_entry_counted(&head16, Some(head16), true, Some(stamp ^ 1), stamp),
            "other bytes"
        );
        assert_eq!(refused(), before + 1, "a failed revalidation is counted");
        assert!(!super::meshlet_entry_counted(&head16, None, false, None, stamp), "unreadable");
        assert_eq!(refused(), before + 2, "an unreadable header is counted");

        let tri = |index_buffer: u64, index_va: u64| super::GeomKey::Triangles {
            flags: 0,
            has_transform: false,
            index_format: 0,
            vertex_format: 0,
            index_count: 3,
            vertex_count: 3,
            index_buffer,
            index_va,
        };
        let before = refits();
        let old = [tri(0x1000 ^ 0xAA, 0x1000)];
        super::note_refit_topology_refusal(&old, &[tri(0x1000 ^ 0xAA, 0x1000)]);
        assert_eq!(refits(), before, "a refit that can proceed is not counted");
        super::note_refit_topology_refusal(&old, &[tri(0x1000 ^ 0xBB, 0x1000)]);
        assert_eq!(refits(), before + 1, "the same address with other bytes is counted");
        super::note_refit_topology_refusal(&old, &[tri(0x2000 ^ 0xBB, 0x2000)]);
        assert_eq!(refits(), before + 1, "another address is not the rewrite hazard");
        assert!(super::topology_only_changed(&old, &[tri(0x1000 ^ 0xBB, 0x1000)]));
        assert!(!super::topology_only_changed(&old, &[tri(0x1000 ^ 0xAA, 0x1000)]));
    }

    /// Off parity (audit §1): with both switches `0` the port must be the
    /// baseline: the refit topology is the plain index buffer, a decode
    /// takes no stamp (so no extra title reads) and stages byte-identical
    /// triangles, and an unreadable transform is the identity. The switch
    /// values themselves are `toggled!`-cached and read once; these pure
    /// decisions are what the cached values feed.
    #[test]
    fn with_both_switches_off_the_baseline_paths_are_unchanged() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let va = 0x1_0000;
        // Off: the topology is the title's index buffer, no XOR.
        assert_eq!(super::refit_topology(true, va, 0), va, "off: the plain index buffer");
        assert_eq!(super::refit_topology(false, va, 0), 0);
        assert_eq!(super::transform_out(None, false), Some(0), "off: identity, as before");

        // SAFETY: plain allocation, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 1 << 12, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 1 << 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        let mesh = base + 0x100;
        let mut ib = Vec::new();
        for w in [2u32, 2, 0, 0, 100, 0, 0, 0, 200, 0, 0, 32_896, 2_113_538] {
            ib.extend_from_slice(&w.to_le_bytes());
        }
        ib.extend((0..203u16).flat_map(|i| i.to_le_bytes()));
        // SAFETY: the whole page is committed and ours.
        unsafe { std::ptr::copy_nonoverlapping(ib.as_ptr(), mesh as *mut u8, ib.len()) };

        // Off: no stamp asked for, so no source span and no stamp read.
        let mut plain = Vec::new();
        let (off, n, source, stamp) =
            super::decode_title_meshlet_ib(mesh, 9, 1000, false, false, &mut plain).expect("decoded");
        assert_eq!((source, stamp), (0, 0), "off: no stamp, no extra reads");
        // On: the same triangles, byte for byte, with a stamp.
        let mut stamped = Vec::new();
        let (off_on, n_on, source_on, stamp_on) =
            super::decode_title_meshlet_ib(mesh, 9, 1000, false, true, &mut stamped).expect("decoded");
        assert_ne!(source_on, 0, "on: the source span");
        assert_ne!(stamp_on, 0, "on: the stamp");
        assert_eq!(n, n_on);
        assert_eq!(
            &plain[off as usize..off as usize + n as usize * 2],
            &stamped[off_on as usize..off_on as usize + n_on as usize * 2],
            "off and on stage the same triangles"
        );

        // SAFETY: our reservation.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    /// Audit §3.5 (S8/S9): a transform that reads is returned unchanged
    /// whether `LVINUX_HW_RT_TX_MISSING_OUT` is on or off; the switch only
    /// decides what an unreadable one gets. S8 (`missing_transform_out`
    /// returning `None` unconditionally) and S9 (the off path returning
    /// `None`) turn this red.
    #[test]
    fn a_readable_transform_is_returned_unchanged_under_both_switches() {
        let readable = 0x1234_5670;
        assert_eq!(super::transform_out(Some(readable), true), Some(readable), "on: unchanged");
        assert_eq!(super::transform_out(Some(readable), false), Some(readable), "off: unchanged");
        assert_eq!(super::transform_out(None, true), None, "on: unreadable is inactive");
        assert_eq!(super::transform_out(None, false), Some(0), "off: unreadable is the identity");
    }

    /// `LVINUX_AS_POOL`: a buffer is the pool's only from the retire object's
    /// `Drop` on; until then a build looking for one is given nothing. The
    /// synthetic ids stand in for the resources, so no adapter is needed.
    #[test]
    fn a_buffer_is_pooled_only_once_its_retirement_has_run() {
        use super::{AsKind, AsPool};
        let pool = std::sync::Mutex::new(AsPool::<u64>::new());
        // The `HostAs` dropped: the buffer is staged, its retire object made.
        let token = pool.lock().unwrap().stage(AsKind::Tlas, 4 << 20, 7);
        // A build at once: the buffer is still in the retire queue.
        assert_eq!(
            pool.lock().unwrap().take(AsKind::Tlas, 4 << 20),
            None,
            "still in the retire queue: a new build must get another buffer"
        );
        // The retire queue runs the return object's `Drop`: released with room.
        pool.lock().unwrap().release(token, true);
        assert_eq!(pool.lock().unwrap().take(AsKind::Tlas, 4 << 20), Some((4 << 20, 7)));
    }

    /// The pool takes the smallest buffer of its kind at least the need,
    /// never one too small and never one of the other kind.
    #[test]
    fn the_pool_takes_the_smallest_buffer_big_enough_of_its_kind() {
        use super::{AsKind, AsPool};
        fn put(pool: &mut AsPool<u64>, kind: super::AsKind, size: u64, id: u64) {
            let token = pool.stage(kind, size, id);
            pool.release(token, true);
        }
        let mut pool = AsPool::<u64>::new();
        put(&mut pool, AsKind::Tlas, 4 << 20, 4);
        put(&mut pool, AsKind::Tlas, 16 << 20, 16);
        put(&mut pool, AsKind::Tlas, 8 << 20, 8);
        put(&mut pool, AsKind::Blas, 8 << 20, 108);
        assert_eq!(pool.take(AsKind::Tlas, 5 << 20), Some((8 << 20, 8)), "the smallest at least the need");
        assert_eq!(pool.take(AsKind::Tlas, 1), Some((4 << 20, 4)), "the smallest, whatever the need below it");
        assert_eq!(pool.take(AsKind::Tlas, 9 << 20), Some((16 << 20, 16)));
        assert_eq!(pool.take(AsKind::Tlas, 17 << 20), None, "nothing big enough: a new buffer");
        assert_eq!(pool.take(AsKind::Blas, 1), Some((8 << 20, 108)), "its own kind");
        assert_eq!(pool.take(AsKind::Tlas, 1), None, "a BLAS buffer is never a TLAS's, and sizes do not cross kinds");
    }

    /// The pool is bounded: no one size keeps more than
    /// [`AS_POOL_PER_BUCKET`] buffers, a kind no more bytes than its cap (the
    /// oldest go), and a buffer bigger than a kind's whole cap is let go when
    /// the retire queue releases it.
    #[test]
    fn the_pool_is_bounded_by_kind_and_bucket() {
        use super::{AS_POOL_PER_BUCKET, AsKind, AsPool, as_pool_cap, kind_index};
        // One size bucket.
        let mut pool = AsPool::<u64>::new();
        for id in 0..(AS_POOL_PER_BUCKET as u64 + 2) {
            let token = pool.stage(AsKind::Tlas, 4 << 20, id);
            pool.release(token, true);
        }
        assert_eq!(pool.ready_len(AsKind::Tlas), AS_POOL_PER_BUCKET, "one size keeps no more");
        assert_eq!(pool.take(AsKind::Tlas, 4 << 20), Some((4 << 20, 2)), "the oldest two went");
        // A kind's bytes: 8 x 16 MiB is the TLAS cap, so the ninth lets the
        // oldest go.
        let mut pool = AsPool::<u64>::new();
        for id in 0..9u64 {
            let token = pool.stage(AsKind::Tlas, 16 << 20, 100 + id);
            pool.release(token, true);
        }
        assert!(pool.ready_bytes(AsKind::Tlas) <= as_pool_cap(AsKind::Tlas), "the byte cap holds");
        assert_eq!(pool.ready_len(AsKind::Tlas), 8, "the ninth release let the oldest go");
        assert_eq!(pool.take(AsKind::Tlas, 1), Some((16 << 20, 101)), "the oldest of the eight");
        // Bigger than the whole cap: let go at the release, not kept then
        // trimmed.
        let mut pool = AsPool::<u64>::new();
        let token = pool.stage(AsKind::Tlas, as_pool_cap(AsKind::Tlas) + 1, 1);
        pool.release(token, true);
        assert_eq!(pool.ready_len(AsKind::Tlas), 0);
        assert_eq!(pool.let_go[kind_index(AsKind::Tlas)], 1);
    }

    /// With the card over its budget when the retire queue runs, the buffer is
    /// let go at the moment it would have been freed without the pool; when
    /// the card goes over later, the drain empties the pool.
    #[test]
    fn a_buffer_with_no_room_is_let_go_and_over_budget_drains_the_pool() {
        use super::{AsKind, AsPool, kind_index};
        let mut pool = AsPool::<u64>::new();
        let token = pool.stage(AsKind::Tlas, 4 << 20, 1);
        pool.release(token, false);
        assert_eq!(pool.ready_len(AsKind::Tlas), 0, "no room at the release: let go");
        assert_eq!(pool.take(AsKind::Tlas, 1), None);
        let token = pool.stage(AsKind::Tlas, 4 << 20, 2);
        pool.release(token, true);
        assert_eq!(pool.ready_len(AsKind::Tlas), 1);
        pool.drain();
        assert_eq!(pool.ready_len(AsKind::Tlas), 0, "over budget: nothing held");
        assert_eq!(pool.take(AsKind::Tlas, 4 << 20), None);
        assert_eq!(pool.let_go[kind_index(AsKind::Tlas)], 2, "both let go counted");
    }

    /// Off parity: with the switch unset or not exactly `1`, no request asks
    /// the pool, so `alloc_or_reuse_as` takes the branch it took before (one
    /// `create_default_buffer`, no counter); a BLAS is never pooled at all;
    /// and the pool keeps nothing at or over the budget the pools are sized
    /// from.
    #[test]
    fn the_pool_asks_nothing_when_off_and_keeps_nothing_over_budget() {
        use super::{AsKind, as_pool_admits, as_pool_asks, switched_on};
        use std::ffi::OsStr;
        assert!(!as_pool_asks(switched_on(None), AsKind::Tlas), "unset: off");
        assert!(!as_pool_asks(switched_on(Some(OsStr::new("0"))), AsKind::Tlas), "0: off");
        assert!(!as_pool_asks(switched_on(Some(OsStr::new("true"))), AsKind::Tlas), "not exactly 1: off");
        assert!(as_pool_asks(switched_on(Some(OsStr::new("1"))), AsKind::Tlas), "1: on");
        assert!(!as_pool_asks(true, AsKind::Blas), "a BLAS buffer is never pooled yet");
        assert!(as_pool_admits(Some([8000 << 20, 7999 << 20, 0, 0])), "under the budget: room");
        assert!(!as_pool_admits(Some([8000 << 20, 8000 << 20, 0, 0])), "at it: empty");
        assert!(!as_pool_admits(Some([8000 << 20, 8001 << 20, 0, 0])), "over it: empty");
        assert!(!as_pool_admits(None), "no answer (no host, or a removed device): empty");
    }

    // --- Rehydrated structures kept by their full inputs ---

    /// This lane's tests compile for a Windows target and cannot run where
    /// the build runs: the verifier and the key arithmetic are checked at
    /// const-eval, so a sabotage of either fails the build itself. Sabotage
    /// `material_same` to answer `true` (or drop a byte comparison) and be
    /// red here with E0080.
    const _: () = assert!(super::material_same(b"same", b"same"));
    const _: () = assert!(!super::material_same(b"same", b"samf"));
    const _: () = assert!(!super::material_same(b"same", b"same "));
    const _: () = assert!(!super::material_same(b"", b"x"));
    const _: () = assert!(super::material_same(b"", b""));
    const _: () = assert!(super::REHYDRATE_FULL_BYTES == 64 << 20);
    const _: () = assert!(super::REHYDRATE_FULL_MATERIAL < super::REHYDRATE_FULL_BYTES);
    const _: () = assert!(!super::REHYDRATE_MAGIC.is_empty());
    const _: () = assert!(core::mem::size_of::<blake3::Hash>() == 32);
    // `Option`'s equality is not const on this toolchain: ask its arms.
    const fn is_some(v: Option<u64>, want: u64) -> bool {
        match v {
            Some(got) => got == want,
            None => false,
        }
    }
    // A quant24 read: the 32-byte header, then (vcount - 1) * stride + 8.
    const _: () = assert!(is_some(super::quant24_read(4, 8), 64));
    const _: () = assert!(is_some(super::quant24_read(1, 8), 40));
    const _: () = assert!(is_some(super::quant24_read(4, 0x8008), 64), "the winding bit is not stride");
    const _: () = assert!(super::quant24_read(0, 8).is_none());
    // A meshlet body: 12 + meshlets * 16 + tris * 4; the vertex indices
    // begin past every packed triangle.
    const fn used_end(icount: u32, w0: u32, w1: u32) -> Option<u64> {
        match super::meshlet_spans(icount, w0, w1) {
            Some(spans) => Some(spans.used_end),
            None => None,
        }
    }
    const fn vi_off(icount: u32, w0: u32, w1: u32) -> Option<u64> {
        match super::meshlet_spans(icount, w0, w1) {
            Some(spans) => Some(spans.vertex_indices),
            None => None,
        }
    }
    const _: () = assert!(is_some(used_end(6, 1, 3), 36));
    const _: () = assert!(is_some(vi_off(6, 1, 3), 40));
    const _: () = assert!(used_end(0, 1, 3).is_none(), "no triangle");
    const _: () = assert!(used_end(6, 0, 3).is_none(), "no meshlet");
    const _: () = assert!(is_some(vi_off(6, 3, 0xFFFF_FFFF), 12 + 48 + 0xFFFF_FFFFu64 * 4));
    // The meshlet reach scan, pinned on a body built here: 2 meshlets, 2
    // packed triangles. Meshlet 0's base_vi is 5; meshlet 1's is 0x10007
    // (m0 0x4000 sets bit 16, m1 7 the low bits). Triangle 0 names meshlet 1
    // with local indices 0, 1, 2: reach 0x10007 + 2 + 1 = 65546. Triangle 1
    // names meshlet 3, which the header lacks: its 7-bit indices must be
    // ignored (a scan that took them would read a header past the packed
    // triangles). Four bytes of slack past `used_end` (a stamping copy reads
    // on to the vertex indices): a scan that shifts its base stays in bounds
    // and fails on the value, not on an index panic.
    const MESHLET_BODY: [u8; 56] = {
        let mut b = [0u8; 56];
        b[16] = 5; // meshlet 0 header: m1 = 5
        b[29] = 0x40; // meshlet 1 header: m0 = 0x4000
        b[32] = 7; // meshlet 1 header: m1 = 7
        // packed triangle 0 at [44..48]: (1 << 21) | (2 << 14) | (1 << 7)
        b[44] = 0x80;
        b[45] = 0x80;
        b[46] = 0x20;
        // packed triangle 1 at [48..52]: (3 << 21) | (127 << 14) | (127 << 7) | 127
        b[48] = 0xFF;
        b[49] = 0xFF;
        b[50] = 0x7F;
        b
    };
    const MESHLET_SPANS: super::MeshletSpans =
        super::MeshletSpans { used_end: 52, vertex_indices: 52, tris: 2, meshlets: 2 };
    const _: () = assert!(super::meshlet_reach(&MESHLET_BODY, MESHLET_SPANS) == 65546);
    // The counter slots the report line names stay inside the array.
    const _: () = assert!(super::RH_UNSENT < super::RH_CHANGED);
    const _: () = assert!(super::RH_CHANGED < super::RH_SLOTS);

    /// The shared meshlet scan agrees with the loop the read in place makes
    /// (`decode_title_meshlet_ib_in_place`) over deterministic bodies,
    /// including packed triangles that name a meshlet the header lacks.
    /// Sabotage: shift the packed-triangle base by a byte (a dropped index
    /// byte) and the scan and the loop disagree; [`MESHLET_BODY`]'s pin then
    /// fails at const eval too.
    #[test]
    fn the_meshlet_reach_scan_agrees_with_the_read_in_places_loop() {
        use super::{MeshletSpans, meshlet_reach};
        fn reference_reach(body: &[u8], spans: MeshletSpans) -> u32 {
            let packed_off = spans.used_end as usize - spans.tris as usize * 4;
            let mut reach = 0u32;
            for t in 0..spans.tris as usize {
                let at = packed_off + t * 4;
                let packed = u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
                let meshlet_id = (packed >> 21) & 0x7FF;
                if meshlet_id < spans.meshlets {
                    let h = 12 + meshlet_id as usize * 16;
                    let m0 = u32::from_le_bytes(body[h..h + 4].try_into().unwrap());
                    let m1 = u32::from_le_bytes(body[h + 4..h + 8].try_into().unwrap());
                    let base = ((m0 << 2) & 0x1_0000) | (m1 & 0xFFFF);
                    let max_loc = (packed & 0x7F).max((packed >> 7) & 0x7F).max((packed >> 14) & 0x7F);
                    reach = reach.max(base + max_loc + 1);
                }
            }
            reach
        }
        let mut seed = 0x9E37_79B9u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for case in 0..512u32 {
            let meshlets = 1 + case % 4;
            let tris = 1 + (case / 4) % 6;
            let packed_off = 12 + meshlets as usize * 16;
            let used_end = packed_off + tris as usize * 4;
            let mut body = vec![0u8; used_end];
            for m in 0..meshlets as usize {
                let at = 12 + m * 16;
                body[at..at + 4].copy_from_slice(&next().to_le_bytes());
                body[at + 4..at + 8].copy_from_slice(&next().to_le_bytes());
            }
            for t in 0..tris as usize {
                // Every third triangle names a meshlet the header lacks.
                let id = if t % 3 == 2 { meshlets + (next() & 0x7) } else { next() % meshlets };
                let locs = next() & 0x1F_FFFF;
                let packed = (id << 21) | locs;
                let at = packed_off + t * 4;
                body[at..at + 4].copy_from_slice(&packed.to_le_bytes());
            }
            let spans = MeshletSpans {
                used_end: used_end as u64,
                vertex_indices: used_end as u64,
                tris,
                meshlets,
            };
            assert_eq!(meshlet_reach(&body, spans), reference_reach(&body, spans), "case {case}");
        }
        assert_eq!(meshlet_reach(&MESHLET_BODY, MESHLET_SPANS), 65546);
    }

    /// A key that matches is still not a hit when the bytes differ — the
    /// sampled-key design this replaces could not tell two inputs apart
    /// (`target/nogo-audit.md` N6(i)).
    #[test]
    fn a_kept_rehydrate_is_served_only_while_its_material_is_identical() {
        use super::{RehydrateCache, RehydrateLook, material_same};
        assert!(material_same(b"same", b"same"));
        assert!(!material_same(b"same", b"samf"));
        assert!(!material_same(b"same", b"same "), "a longer material is not the same");
        let mut cache = RehydrateCache::new(64 << 20);
        let key = blake3::hash(b"same");
        assert!(matches!(cache.look(&key, b"same"), RehydrateLook::Miss), "nothing kept yet");
        let mut evicted = 0;
        assert!(cache.store(key, b"same".to_vec(), 7u32, 1, &mut evicted).is_empty());
        assert_eq!(evicted, 0);
        assert_eq!(cache.kept(), (1, 5), "the material and the structure's bytes");
        match cache.look(&key, b"same") {
            RehydrateLook::Hit(kept) => assert_eq!(kept, 7, "the kept structure"),
            _ => panic!("the same bytes under the same key are a hit"),
        }
        // The same key, other bytes: never served; the build replaces it.
        assert!(matches!(cache.look(&key, b"diff"), RehydrateLook::OtherInputs));
        assert!(matches!(cache.look(&key, b"same!"), RehydrateLook::OtherInputs));
        let mut evicted = 0;
        let gone = cache.store(key, b"diff".to_vec(), 9u32, 1, &mut evicted);
        assert_eq!(gone, vec![7], "the stale entry comes back to be dropped");
        assert_eq!(evicted, 0, "a replacement is not an eviction");
        assert_eq!(cache.kept(), (1, 5));
        match cache.look(&key, b"diff") {
            RehydrateLook::Hit(kept) => assert_eq!(kept, 9, "the rebuilt entry"),
            _ => panic!("the replacement is what the key names now"),
        }
    }

    /// The bound evicts the least recently used entry first, and a look is a
    /// use. Sabotage: rank by insertion alone and `b` (used before `a`) goes.
    #[test]
    fn the_rehydrate_cache_evicts_the_least_recently_used_first() {
        use super::{RehydrateCache, RehydrateLook};
        // Four 10-byte entries in a 30-byte cache: the least recently used
        // of the three goes when the fourth arrives.
        let mut cache = RehydrateCache::new(30);
        let mut evicted = 0;
        for (material, kept) in [(b"a", 1u32), (b"b", 2), (b"c", 3)] {
            assert!(
                cache.store(blake3::hash(material), material.to_vec(), kept, 9, &mut evicted).is_empty()
            );
        }
        assert_eq!(cache.kept(), (3, 30));
        // Use `a`: `b` is now the least recently used.
        assert!(matches!(cache.look(&blake3::hash(b"a"), b"a"), RehydrateLook::Hit(1)));
        let gone = cache.store(blake3::hash(b"d"), b"d".to_vec(), 4, 9, &mut evicted);
        assert_eq!(gone, vec![2], "the least recently used (b), not the oldest (a)");
        assert_eq!(evicted, 1);
        assert_eq!(cache.kept(), (3, 30));
        assert!(matches!(cache.look(&blake3::hash(b"a"), b"a"), RehydrateLook::Hit(1)), "a was used: kept");
        assert!(matches!(cache.look(&blake3::hash(b"b"), b"b"), RehydrateLook::Miss));
        assert!(matches!(cache.look(&blake3::hash(b"c"), b"c"), RehydrateLook::Hit(3)));
        assert!(matches!(cache.look(&blake3::hash(b"d"), b"d"), RehydrateLook::Hit(4)));
        // An entry heavier than the whole bound is not kept at all.
        let mut cache = RehydrateCache::new(30);
        let mut evicted = 0;
        assert!(cache.store(blake3::hash(b"big"), b"big".to_vec(), 5u32, 100, &mut evicted).is_empty());
        assert!(matches!(cache.look(&blake3::hash(b"big"), b"big"), RehydrateLook::Miss));
        assert_eq!(cache.kept(), (0, 0));
    }

    /// `LVINUX_HW_RT_REHYDRATE_FULL` keys only what the CPU decodes from
    /// title memory at translation: the quant24 vertex buffer with a meshlet
    /// index buffer (or the non-indexed form). A plain-format buffer, a
    /// transform and an AABB geometry read bytes this key cannot compare.
    #[test]
    fn a_rehydrate_is_keyed_only_for_the_cpu_decoded_geometry_forms() {
        use super::{Unkeyed, rehydrate_shape};
        let build = |vertex_format: u32, index_format: u32, index_count: u32| OwnedBuild {
            dest_va: 0xA000,
            source_va: 0xB000,
            is_tlas: false,
            is_rehydrate: true,
            flags: 0,
            num_descs: 1,
            instance_descs_va: 0,
            geometries: vec![OwnedGeometry::Triangles {
                flags: 0,
                transform3x4: 0,
                index_format,
                vertex_format,
                index_count,
                vertex_count: 12,
                index_buffer: 0x10_0000,
                vertex_buffer: 0x20_0000,
                vertex_stride: 8,
            }],
            postbuild: Vec::new(),
        };
        assert_eq!(rehydrate_shape(&build(16, 53, 9)), Ok(()), "quant24 vertices, meshlet indices");
        assert_eq!(rehydrate_shape(&build(16, 0, 0)), Ok(()), "quant24 vertices, not indexed");
        assert_eq!(rehydrate_shape(&build(1, 53, 9)), Err(Unkeyed::PlainInput), "a plain vertex format");
        assert_eq!(rehydrate_shape(&build(16, 39, 9)), Err(Unkeyed::PlainInput), "a plain index format");
        assert_eq!(rehydrate_shape(&build(16, 53, 2)), Err(Unkeyed::BadShape), "no triangle decoded");
        let mut with_tx = build(16, 53, 9);
        if let OwnedGeometry::Triangles { transform3x4, .. } = &mut with_tx.geometries[0] {
            *transform3x4 = 0x30_0000;
        }
        assert_eq!(rehydrate_shape(&with_tx), Err(Unkeyed::Transform), "a transform reads a shadow copy");
        let mut procedural = build(16, 53, 9);
        procedural.geometries =
            vec![OwnedGeometry::Aabbs { flags: 0, count: 1, start_address: 0x1000, stride: 24 }];
        assert_eq!(rehydrate_shape(&procedural), Err(Unkeyed::Procedural));
        let mut postbuild = build(16, 53, 9);
        postbuild.postbuild = vec![(0x2000, 0)];
        assert_eq!(rehydrate_shape(&postbuild), Err(Unkeyed::Postbuild));
    }
}
