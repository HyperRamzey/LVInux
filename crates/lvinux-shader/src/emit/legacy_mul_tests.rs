//! `LVINUX_LEGACY_MUL_FORMS` (`emit::cost`, off by default): the instruction census of a
//! legacy product with the rewrite off and on, from a synthetic program of this tree's own
//! making. The multiply is the one lever over `v_mul_legacy_f32`, and the title's heavy
//! compute programs are full of it: the container behind pipeline `d9978`
//! (`CS_ReconstructRaymarchClassifiedFull`) disassembles to 546 of them, with 0 FP16
//! operations and 0 `v_movrel*` (the 2026-12-02 census under `vic-static`). From Darner
//! `de329bf`; its forms are the ones [`super::cost::legacy_mul_form`] names.
//!
//! No card: the census reads the DXIL the translation wrote. The encoders below are the
//! ones `valu_tests` (Windows) builds its programs with; they are repeated here so the
//! test runs wherever the crate does.

use super::census;
use super::{HostShader, lower};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

/// SOP1 `s_mov_b32 sdst, src0`.
const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

/// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` (soffset = null).
const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
        125 << 25,
    ]
}

/// VOP1 `op vdst, src0` (`src0`: 0..105 = SGPR, 256..511 = VGPR).
const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
}

/// VOP3 `op vdst, src0, src1, src2` (no modifiers).
const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [
        0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
        (src0 as u32 & 0x1FF) | (src1 as u32 & 0x1FF) << 9 | (src2 as u32 & 0x1FF) << 18,
    ]
}

/// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:0`.
const fn buffer_store_dword(vdata: u8, srsrc: u8) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

const fn sgpr(n: u8) -> u16 {
    n as u16
}

/// A 1-thread synthetic RDNA2 compute program whose `v1` is a dword of the UAV descriptor
/// the program loads (a value only the run knows, so nothing folds it away), running
/// `body` (which leaves its result in `v0`) and storing `v0` to dword 0 of the UAV.
fn build(body: &[u32]) -> HostShader {
    let mut words = Vec::new();
    words.push(s_mov_b32(5, 0x80)); // s5 = 0: the descriptor table's address
    words.extend_from_slice(&s_load_dwordx4(8, 4)); // the UAV's descriptor into s[8:11]
    words.push(vop1(0x001, 1, sgpr(8))); // v1 = a dword of it
    words.extend_from_slice(body);
    words.extend_from_slice(&buffer_store_dword(0, 8));
    words.push(S_ENDPGM);

    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
            threads: [1, 1, 1],
        }),
        code,
    };

    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res =
        resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let raised = io::raise(&p, &native).expect("io::raise");
    let lowered = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &raised,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower");

    HostShader {
        ray_queries: Default::default(),
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
    }
}

/// `body` translated with exactly the `cost` rewrites of `set`, and the census of what was
/// written.
fn counted(set: u32, body: &[u32]) -> census::Census {
    super::cost::with(set, || {
        census::counting(|| {
            let shader = build(body);
            census::take(&shader.dxil).expect("the module was counted")
        })
    })
}

fn count(c: &census::Census, kind: &str) -> u32 {
    c.counts[census::KINDS.iter().position(|k| *k == kind).expect("a kind")]
}

const V_MUL_LEGACY_F32: u16 = 0x107;

/// A legacy product of a value with itself is the plain product with the switch on; of a
/// value and a finite constant of size over 1, a product plus `+0`. Without the switch the
/// zero test and its select stay. The census counts what the translation wrote.
#[test]
fn a_legacy_product_leaves_out_its_zero_test_with_the_switch() {
    let cost = super::cost::Rewrite::LegacyMulForms as u32;
    for (what, body) in [
        ("v_mul_legacy_f32 v0, v1, 2.0", vop3(V_MUL_LEGACY_F32, 0, 257, 244, 0)),
        ("v_mul_legacy_f32 v0, v1, v1", vop3(V_MUL_LEGACY_F32, 0, 257, 257, 0)),
    ] {
        let off = counted(0, &body);
        let on = counted(cost, &body);
        eprintln!(
            "{what}: off {} total, {} select; on {} total, {} select",
            count(&off, "total"),
            count(&off, "select"),
            count(&on, "total"),
            count(&on, "select"),
        );
        assert!(
            count(&off, "select") > count(&on, "select"),
            "{what}: the zero test's select stays with the switch on ({} selects off, {} on)",
            count(&off, "select"),
            count(&on, "select"),
        );
        assert!(
            count(&on, "total") < count(&off, "total"),
            "{what}: {} instructions with the switch on, {} without",
            count(&on, "total"),
            count(&off, "total"),
        );
    }
}
