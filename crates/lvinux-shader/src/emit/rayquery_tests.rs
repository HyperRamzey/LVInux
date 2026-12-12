//! Hardware ray tracing (`LVINUX_HW_RT=1`, `lower/rayquery.rs`): the
//! lifting of the console's traversal loops to DXR 1.1 `RayQuery`.
//!
//! - A node test that is not a traversal loop (the synthetic program of
//!   `intersect_tests.rs`) is not lifted: the program keeps its software walk,
//!   unchanged, and says why.
//! - A `RayQuery` program as `rayquery.rs` emits it (handle in the entry, the
//!   structure at [`SLOT_TLAS_BASE`], `Proceed` loop, committed getters)
//!   passes `dxil.dll` and makes a compute pipeline on WARP with the root
//!   signature the host builds for it.
//! - Offline, by hand (`--ignored`): the title's ray-tracing programs of a
//!   local `known-shaders.bin` (`LVINUX_KNOWN_SHADERS`, never in the
//!   repository), how many of their loops are lifted, and that every lifted
//!   one validates. It prints counts and the programs' short hashes only.
//!
//! Written for this tree; the lifting is ported from
//! Leslie-d-a/VIctory-NVIDIA-HWRT 570a7f7c, original by dakisback2 85b0b11b.

use super::bitcode::{Attr, Cast, Term, pred};
use super::intersect_tests::{WHOLE, native, program};
use super::shader::{SLOT_TLAS_BASE, Shader, rq_op};
use super::{HostShader, TEST_HW_RT, lower, validator};
use crate::native::HwStage;
use crate::{io, ir, resource, structure};

/// `TEST_HW_RT` set for the scope (and the host's 32-lane waves, as NVIDIA's).
struct HwRt(Option<bool>, Option<u32>);

impl HwRt {
    fn on(on: bool) -> Self {
        Self(TEST_HW_RT.replace(Some(on)), lower::TEST_HOST_WAVE.replace(Some(32)))
    }
}

impl Drop for HwRt {
    fn drop(&mut self) {
        TEST_HW_RT.set(self.0);
        lower::TEST_HOST_WAVE.set(self.1);
    }
}

fn lowered(words: &[u32]) -> (Vec<u8>, super::RayQueries) {
    let native = native(words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("io::raise");
    let l = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lowered");
    assert!(l.tlas_srvs.is_empty() || l.ray_queries.lifted() > 0);
    (l.dxil, l.ray_queries)
}

#[test]
fn a_node_test_outside_a_traversal_loop_keeps_the_software_walk_and_says_why() {
    let words = program(true, WHOLE);
    let (off, none) = {
        let _g = HwRt::on(false);
        lowered(&words)
    };
    assert_eq!(none, super::RayQueries::default(), "nothing is counted with the switch off");
    let (on, rq) = {
        let _g = HwRt::on(true);
        lowered(&words)
    };
    assert_eq!(rq.found, [1, 0], "the one bvh64 site is found");
    assert_eq!(rq.lifted, [0, 0], "and not lifted");
    assert!(rq.tlas_srvs.is_empty());
    let why = rq.why.expect("a reason");
    assert!(why.contains("not inside a natural loop"), "{why}");
    let missed = {
        let _g = HwRt::on(false);
        let _m = Miss::on();
        lowered(&words).0
    };
    assert_ne!(missed, off, "the miss form is not the walk");
    assert_eq!(on, missed, "the program falls back to the software walk's miss form");
}

/// `LVINUX_HW_RT_LIFT=0` (#3706 diagnostic): with hardware ray tracing on,
/// no loop is lifted and the program is the software walk's forced-miss
/// form, both node-test forms.
#[test]
fn with_hw_rt_lift_0_the_program_is_the_fallback_miss_form() {
    for wide in [true, false] {
        let words = program(wide, WHOLE);
        let missed = {
            let _g = HwRt::on(false);
            let _m = Miss::on();
            lowered(&words).0
        };
        let (unlifted, rq) = {
            let _g = HwRt::on(true);
            let old = super::TEST_HW_RT_LIFT.replace(Some(false));
            let out = lowered(&words);
            super::TEST_HW_RT_LIFT.set(old);
            out
        };
        assert_eq!(rq.lifted, [0, 0], "wide={wide}: nothing lifted");
        assert!(rq.tlas_srvs.is_empty(), "wide={wide}: no structure bound");
        assert_eq!(unlifted, missed, "wide={wide}: the fallback-miss form");
    }
}

/// `TEST_MISS` set for the scope (as `LVINUX_BVH_MISS=1`).
struct Miss(bool);

impl Miss {
    fn on() -> Self {
        Self(super::lower::intersect::TEST_MISS.replace(true))
    }
}

impl Drop for Miss {
    fn drop(&mut self) {
        super::lower::intersect::TEST_MISS.set(self.0);
    }
}

/// With `LVINUX_HW_RT=1` the title's builder never runs, so the console
/// structures are never written: a loop left on the software walk misses
/// every node even with `LVINUX_BVH_MISS=0` (here: `TEST_MISS` off, the
/// switch unset), or it would walk memory nobody filled (#3706: a device
/// removal after about 100 s). Both node-test forms.
#[test]
fn with_hardware_ray_tracing_the_fallback_misses_even_with_bvh_miss_0() {
    for wide in [true, false] {
        let words = program(wide, WHOLE);
        assert!(!super::lower::intersect::TEST_MISS.get());
        let walk = {
            let _g = HwRt::on(false);
            lowered(&words).0
        };
        let missed = {
            let _g = HwRt::on(false);
            let _m = Miss::on();
            lowered(&words).0
        };
        let _g = HwRt::on(true);
        assert!(super::bvh_miss(), "wide={wide}: hardware path, the fallback misses");
        let (fallback, rq) = lowered(&words);
        assert_eq!(rq.lifted, [0, 0], "wide={wide}: not lifted, so the fallback");
        assert_ne!(fallback, walk, "wide={wide}: not the walk");
        assert_eq!(fallback, missed, "wide={wide}: the miss form");
    }
}

#[test]
fn a_node_test_of_the_32_bit_form_alone_is_not_lifted_either() {
    let words = program(false, WHOLE);
    let _g = HwRt::on(true);
    let (_, rq) = lowered(&words);
    assert_eq!(rq.found, [0, 1]);
    assert_eq!(rq.lifted, [0, 0]);
    assert!(rq.why.is_some());
}

/// A compute program as `emit_ray_query` builds one: the handle allocated in
/// the entry block, `TraceRayInline` on the structure at [`SLOT_TLAS_BASE`],
/// a `Proceed` loop committing non-opaque triangles, the committed getters,
/// stored to the root UAV `u0`.
fn ray_query_program() -> HostShader {
    let mut s = Shader::new(false);
    s.threads = Some([32, 1, 1]);
    let entry = s.entry;
    let tlas = s.root_tlas_handle(SLOT_TLAS_BASE);
    let uav = s.root_uav_handle(0);
    let rq = s.allocate_ray_query(entry, 0);
    let zero = s.m.i32(0);
    let mask = s.m.i32(0xFF);
    let f = |s: &mut Shader, x: f32| s.m.f32(x.to_bits());
    let (ox, oy, oz) = (f(&mut s, 0.25), f(&mut s, 0.25), f(&mut s, -2.0));
    let (dx, dy, dz) = (f(&mut s, 0.0), f(&mut s, 0.0), f(&mut s, 1.0));
    let (tmin, tmax) = (f(&mut s, 0.001), f(&mut s, 100.0));
    s.ray_query_trace_inline(entry, rq, tlas, zero, mask, [ox, oy, oz], tmin, [dx, dy, dz], tmax);
    let (head, body, commit, latch, done) =
        (s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block());
    s.m.terminate(entry, Term::Br(head));
    let more = s.ray_query_proceed(head, rq);
    s.m.terminate(head, Term::CondBr(more, body, done));
    let kind = s.ray_query_state_i32(body, rq, rq_op::CANDIDATE_TYPE);
    let triangle = s.m.cmp(body, pred::EQ, kind, zero);
    s.m.terminate(body, Term::CondBr(triangle, commit, latch));
    s.ray_query_commit_non_opaque(commit, rq);
    s.m.terminate(commit, Term::Br(latch));
    s.m.terminate(latch, Term::Br(head));
    let i32t = s.t.i32;
    let void = s.t.void;
    let status = s.ray_query_state_i32(done, rq, rq_op::COMMITTED_STATUS);
    let t = s.ray_query_state_f32(done, rq, rq_op::COMMITTED_RAY_T);
    let t = s.m.cast(done, Cast::Bitcast, t, i32t);
    let u = s.ray_query_state_vec_f32(done, rq, rq_op::COMMITTED_TRIANGLE_BARYCENTRICS, 0);
    let u = s.m.cast(done, Cast::Bitcast, u, i32t);
    let front = s.ray_query_state_i1(done, rq, rq_op::COMMITTED_TRIANGLE_FRONT_FACE);
    let front = s.m.cast(done, Cast::ZExt, front, i32t);
    let instance = s.ray_query_state_i32(done, rq, rq_op::COMMITTED_INSTANCE_ID);
    let row = s.ray_query_state_matrix_f32(done, rq, rq_op::COMMITTED_OBJ_TO_WORLD_3X4, 0, 3);
    let row = s.m.cast(done, Cast::Bitcast, row, i32t);
    let undef = s.m.undef(i32t);
    let (mask4, align) = (s.m.i8(15), s.m.i32(4));
    let (at0, at16) = (s.m.i32(0), s.m.i32(16));
    s.op(done, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, at0, undef, status, t, u, front, mask4, align]);
    s.op(done, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, at16, undef, instance, row, zero, zero, mask4, align]);
    s.m.terminate(done, Term::Ret);
    HostShader {
        stage: HwStage::Cs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: vec![SLOT_TLAS_BASE],
        root_uavs: vec![0],
        root_indexed_views: Vec::new(),
        ray_queries: super::RayQueries {
            tlas_srvs: vec![(SLOT_TLAS_BASE, 1, 0)],
            found: [1, 0],
            lifted: [1, 0],
            why: None,
        },
    }
}

#[test]
fn a_ray_query_program_declares_inline_ray_tracing() {
    let cs = ray_query_program();
    let c = crate::dxbc::Container::parse(&cs.dxil).expect("a container");
    let sfi0 = c.part(crate::dxbc::FourCC(*b"SFI0")).expect("SFI0");
    let features = u64::from_le_bytes(sfi0.data[..8].try_into().expect("8 bytes"));
    assert_ne!(features & 0x10_0000, 0, "SFI0 declares Raytracing_Tier_1_1");
}

/// The DXR 1.1 `Proceed` iteration cap: a lifted query counts its `Proceed`
/// iterations at the loop latch and, on the iteration that would reach
/// `RAY_QUERY_PROCEED_CAP` (512, the fork's value), calls `rayQuery_Abort` on
/// the way back to the header. `Abort` finalizes the query, so the next
/// `Proceed()` returns `false` and `Committed*()` reads the closest hit
/// committed so far, keeping a wave-divergent `FORCE_NON_OPAQUE` query out of
/// the ~2 s Windows GPU TDR. The loop is the shape `emit_ray_query` emits,
/// wired through the emitter's own `wire_proceed_cap`: removing the cap (the
/// constant, the at-cap branch or the abort call) fails this test.
#[test]
fn a_lifted_proceed_loop_aborts_at_its_512th_iteration() {
    let mut s = Shader::new(false);
    s.threads = Some([32, 1, 1]);
    let entry = s.entry;
    let rq = s.allocate_ray_query(entry, 0);
    let (head, latch, done) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
    let i32t = s.t.i32;
    s.m.terminate(entry, Term::Br(head));
    let iter_phi = s.m.phi(head, i32t);
    let more = s.ray_query_proceed(head, rq);
    s.m.terminate(head, Term::CondBr(more, latch, done));
    let cap = super::lower::rayquery::wire_proceed_cap(&mut s, entry, head, latch, rq, iter_phi);

    // The header's counter PHI is seeded 0 from the entry and comes back from
    // `back`, the only block that returns to the header.
    let zero = s.m.i32(0);
    let incoming = s.m.phi_incoming(iter_phi).expect("the header's counter PHI");
    assert_eq!(incoming, &[(zero, entry), (cap.iter_next, cap.back)][..]);

    // The latch increments the header's counter PHI and compares it `>= 512`,
    // both in the latch so they dominate its branch.
    let (op, a, b) = s
        .m
        .bin_operands(cap.iter_next)
        .expect("the counter's next value is an add");
    assert_eq!(op, super::bitcode::Bin::Add);
    assert_eq!(a, iter_phi, "the counter PHI of the header is what is incremented");
    assert_eq!(s.m.int_value(b), Some(1), "one iteration at a time");
    assert_eq!(s.m.int_value(cap.k_cap), Some(512), "the fork's cap, not a wider one");
    assert!(s.m.cmp_preds().contains(&pred::IUGE), "an unsigned `>=` against the cap");
    let (which, lhs, rhs) = s.m.cmp_operands(cap.at_cap).expect("the cap compare");
    assert_eq!(which, pred::IUGE);
    assert_eq!(lhs, cap.iter_next, "the counter's next value, not the header PHI");
    assert_eq!(rhs, cap.k_cap, "compared against the 512 constant");
    assert_eq!(s.m.defining_block(cap.iter_next), Some(latch), "the add is in the latch");
    assert_eq!(s.m.defining_block(cap.at_cap), Some(latch), "the compare is in the latch");

    // The latch's own terminator branches on the cap, so it dominates both
    // edges; the abort block aborts and falls into `back`; `back` is the
    // loop's only edge into the header.
    let terms = s.m.block_terms();
    let Some(Term::CondBr(cond, abort, back)) = terms[latch] else {
        panic!("the latch must branch on the cap: {:?}", terms[latch]);
    };
    assert_eq!(cond, cap.at_cap, "the latch branches on the cap compare");
    assert_eq!(back, cap.back, "and falls through to the block the caller names");
    assert!(matches!(terms[abort], Some(Term::Br(b)) if b == back), "the abort continues to `back`");
    assert!(matches!(terms[back], Some(Term::Br(h)) if h == head), "`back` is the loop's back edge");

    // The abort is `dx.op.rayQuery_Abort` on this query, with its DXIL opcode,
    // and it is defined in `abort`, the at-cap target of the latch's branch --
    // not on the unconditional way back (`back`), where it would abort on
    // every iteration and defeat the cap.
    let aborts: Vec<_> = s.m.call_args("dx.op.rayQuery_Abort").collect();
    assert_eq!(aborts.len(), 1, "one abort, at the cap");
    assert_eq!(s.m.int_value(aborts[0][0]), Some(i64::from(rq_op::ABORT)));
    assert_eq!(aborts[0][1], rq, "the abort names the query");
    let calls = s.m.block_calls(abort);
    assert_eq!(calls.len(), 1, "the abort block holds exactly one call");
    assert_eq!(calls[0].0, "dx.op.rayQuery_Abort");
    assert_eq!(s.m.int_value(calls[0].1[0]), Some(i64::from(rq_op::ABORT)));
    assert_eq!(calls[0].1[1], rq, "the abort block's call names the query");

    // `Shader::finish` runs the clean-up passes over this module before it
    // writes it, and DEAD drops a call that reads and writes nothing (a void
    // result is never read). Run the module passes here -- `MODULE` by name,
    // not through `shader_opt`, so the check is the same whatever
    // `LVINUX_SHADER_OPT` says -- and assert again, on the optimised IR the
    // container is written from: declaring `rayQuery_Abort` `ReadNone` instead
    // of `NoUnwind` empties `abort` here, and only this assertion sees it.
    s.m.optimise(super::bitcode::opt::MODULE);
    let calls = s.m.block_calls(abort);
    assert_eq!(calls.len(), 1, "the abort call survives the clean-up passes");
    assert_eq!(calls[0].0, "dx.op.rayQuery_Abort");
    assert_eq!(s.m.int_value(calls[0].1[0]), Some(i64::from(rq_op::ABORT)));
    assert_eq!(calls[0].1[1], rq, "the surviving call still names the query");

    // The program still writes as the emitter's DXIL does, declaring DXR 1.1.
    s.m.terminate(done, Term::Ret);
    let dxil = s.finish();
    let c = crate::dxbc::Container::parse(&dxil).expect("a container");
    let sfi0 = c.part(crate::dxbc::FourCC(*b"SFI0")).expect("SFI0");
    let features = u64::from_le_bytes(sfi0.data[..8].try_into().expect("8 bytes"));
    assert_ne!(features & 0x10_0000, 0, "SFI0 declares Raytracing_Tier_1_1");
}

#[test]
#[ignore = "needs dxil.dll and a WARP device with DXR 1.1"]
fn a_ray_query_program_validates_and_makes_a_pipeline_on_warp() {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_DATA_D3D12_OPTIONS5, D3D12_RAYTRACING_TIER_1_1,
    };
    let mut cs = ray_query_program();
    // A rig-gated test fails when its rig is missing: an `eprintln!` here let the test
    // pass without ever validating the program its name promises to validate.
    let mut v = validator::Validator::load(validator::Validator::default_path().as_deref())
        .expect("dxil.dll (the ignored validation test needs the validator)");
    v.validate(&mut cs.dxil).expect("dxil.dll accepts the RayQuery program");
    let host = super::host::Host::new(true).expect("WARP");
    let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: the query writes the structure of the given size.
    let tier = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut o5).cast(),
            size_of_val(&o5) as u32,
        )
    }
    .is_ok()
        && o5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0;
    assert!(tier, "the ignored pipeline test needs a WARP with DXR 1.1");
    host.compute_pipeline(&cs).expect("a compute pipeline with the structure as root SRV t230");
}

/// `cargo test -p lvinux-shader --features host rayquery_tests -- --ignored --nocapture`
/// with `LVINUX_KNOWN_SHADERS` the path of a local `known-shaders.bin`.
#[test]
#[ignore = "reads a local shader cache of the title (LVINUX_KNOWN_SHADERS)"]
fn the_local_shader_cache_lifts_its_ray_queries() {
    // Ignored by default: run by hand with the cache named. Then a missing cache, a
    // missing validator or an empty lift is a failure, not a green skip.
    let path = std::env::var_os("LVINUX_KNOWN_SHADERS")
        .expect("LVINUX_KNOWN_SHADERS (the ignored cache test reads it)");
    let bytes = std::fs::read(&path).expect("the shader cache");
    let _g = HwRt::on(true);
    let mut v = validator::Validator::load(validator::Validator::default_path().as_deref())
        .expect("dxil.dll (the ignored cache test validates every lifted program)");
    let (mut programs, mut whole, mut partly, mut none, mut failed, mut invalid) = (0, 0, 0, 0, 0, 0);
    let (mut found, mut lifted) = ([0u32; 2], [0u32; 2]);
    let mut reasons: std::collections::BTreeMap<String, u32> = Default::default();
    let mut pos = 0;
    while pos + 37 <= bytes.len() {
        let hash = &bytes[pos + 1..pos + 9];
        let len = u32::from_le_bytes(bytes[pos + 33..pos + 37].try_into().expect("4")) as usize;
        pos += 37;
        let Some(container) = bytes.get(pos..pos + len) else { break };
        pos += len;
        let Ok(c) = crate::dxbc::Container::parse(container) else { continue };
        let Some(part) = c.part(crate::dxbc::FourCC::DXIL).or(c.part(crate::dxbc::FourCC::ACCC)) else {
            continue;
        };
        let Ok(natives) = crate::native_programs(part.data) else { continue };
        let walks = natives.iter().filter(|n| n.stage == HwStage::Cs).any(|n| {
            crate::gfx10::decode(&n.code).is_ok_and(|insts| {
                insts.iter().any(|i| i.name().is_some_and(|n| n.starts_with("image_bvh")))
            })
        });
        if !walks {
            continue;
        }
        programs += 1;
        let short: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        match super::translate(container) {
            Ok(mut hs) => {
                let rq = &hs.ray_queries;
                for k in 0..2 {
                    found[k] += u32::from(rq.found[k]);
                    lifted[k] += u32::from(rq.lifted[k]);
                }
                if let Some(why) = &rq.why {
                    *reasons.entry(why.clone()).or_default() += 1;
                }
                let (n, m) = (rq.lifted(), rq.found());
                match (n, m) {
                    (0, _) => none += 1,
                    (n, m) if n == m => whole += 1,
                    _ => partly += 1,
                }
                eprintln!("{short} lifted {n} of {m} (bvh64 {}/{}, bvh32 {}/{}) {:?}", rq.lifted[0], rq.found[0], rq.lifted[1], rq.found[1], rq.why);
                if n > 0
                    && let Err(e) = v.validate(&mut hs.dxil)
                {
                    invalid += 1;
                    eprintln!("  {short} does not validate: {e}");
                }
            }
            Err(e) => {
                failed += 1;
                eprintln!("{short} not translated: {e}");
            }
        }
    }
    eprintln!(
        "ray-tracing programs {programs}: all lifted {whole}, partly {partly}, none {none}, not translated {failed}, lifted not validating {invalid}; loops bvh64 {}/{}, bvh32 {}/{}",
        lifted[0], found[0], lifted[1], found[1]
    );
    for (why, n) in &reasons {
        eprintln!("  {n:5} {why}");
    }
    assert!(programs > 0, "the cache holds no ray-tracing program");
    assert!(
        lifted[0] + lifted[1] > 0,
        "the cache's ray-tracing programs lifted no traversal loop"
    );
    assert_eq!(invalid, 0, "every lifted program validates");
}

/// `TEST_RAY_SKIP` set for the scope (as `LVINUX_RAY_SKIP_PROCEDURAL=1`).
struct RaySkip(Option<bool>);

impl RaySkip {
    fn on(on: bool) -> Self {
        Self(super::lower::rayquery::TEST_RAY_SKIP.with(|c| c.replace(Some(on))))
    }
}

impl Drop for RaySkip {
    fn drop(&mut self) {
        super::lower::rayquery::TEST_RAY_SKIP.with(|c| c.set(self.0));
    }
}

/// `LVINUX_RAY_SKIP_PROCEDURAL` takes only exactly `1`; unset, `0` and
/// anything else leave the flag off.
#[test]
fn the_procedural_skip_switch_takes_only_exactly_1() {
    use super::lower::rayquery::skip_procedural_for;
    use std::ffi::OsStr;
    assert!(!skip_procedural_for(None));
    assert!(!skip_procedural_for(Some(OsStr::new(""))));
    assert!(!skip_procedural_for(Some(OsStr::new("0"))));
    assert!(!skip_procedural_for(Some(OsStr::new("true"))));
    assert!(!skip_procedural_for(Some(OsStr::new("2"))));
    assert!(skip_procedural_for(Some(OsStr::new("1"))));
}

/// `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES` is HLSL's `0x200` (bit 9) and is
/// OR'd into the lifted query's `dx.op.allocateRayQuery` constant only when
/// the switch is on. `0x2a` is a typical site word (force opaque |
/// accept-first-hit | cull front facing).
#[test]
fn a_lifted_query_allocates_with_skip_procedural_only_when_asked() {
    use super::lower::rayquery::{allocated_flags_for, allocate_lifted};
    assert_eq!(
        allocated_flags_for(0, true),
        0x200,
        "RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES is bit 9"
    );
    assert_eq!(allocated_flags_for(0x2a, true), 0x22a);
    assert_eq!(allocated_flags_for(0x2a, false), 0x2a);
    assert_eq!(
        allocated_flags_for(0x2a, true) & !0x200,
        allocated_flags_for(0x2a, false),
        "the switch adds that bit and nothing else"
    );
    for (skip, expected) in [(false, 0x2a), (true, 0x22a)] {
        let _g = RaySkip::on(skip);
        let mut s = Shader::new(false);
        let _rq = allocate_lifted(&mut s, 0x2a);
        let calls: Vec<_> = s.m.call_args("dx.op.allocateRayQuery").collect();
        assert_eq!(calls.len(), 1, "skip={skip}: one allocation");
        assert_eq!(
            s.m.int_value(calls[0][0]),
            Some(178),
            "skip={skip}: dx.op.allocateRayQuery"
        );
        assert_eq!(
            s.m.int_value(calls[0][1]),
            Some(expected),
            "skip={skip}: the const ray flags word"
        );
    }
}
