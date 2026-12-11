use super::{Lowered, Numeric, Parts, buffer_format, code_table_start, half_shift, lower};
use super::super::bitcode::pred;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, spill, structure};

pub(super) const S_ENDPGM: u32 = 0xBF81_0000;

thread_local! {
    pub(super) static INSPECT_OFFSETS: std::cell::Cell<Option<fn(&super::super::bitcode::Module)>> =
        const { std::cell::Cell::new(None) };
    /// A test's look at the values the lowering left in registers (with the
    /// program they belong to), for a value that reaches no call: a load's
    /// extraction, stored to LDS.
    pub(super) static INSPECT_VALUES: std::cell::Cell<
        Option<
            for<'a> fn(
                &'a super::super::bitcode::Module,
                &'a ir::Program,
                &'a std::collections::HashMap<ir::Value, super::Val>,
            ),
        >,
    > = const { std::cell::Cell::new(None) };
}


/// A program's constant table starts after its instructions, unless a
/// load at a fixed offset reads below that.
#[test]
fn the_code_table_starts_after_the_instructions() {
    // s_nop 0, s_endpgm, then 1,000 dwords of constants.
    let mut words = vec![0xBF80_0000, S_ENDPGM];
    words.extend(0..1000u32);
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let p = ir::build(&code, false, 256).unwrap();
    let at = |offset: u32, dynamic: bool| resource::Address {
        param: resource::CODE,
        offset,
        dynamic: dynamic.then_some(ir::Value(0)),
        dynamic2: None,
    };
    let (computed, fixed_after, fixed_inside) = (at(0, true), at(12, false), at(4, false));
    // A load at a computed offset from the code's start: the table is
    // the constants only, not the whole program.
    assert_eq!(code_table_start(&p, &[&computed], 0), 8);
    assert_eq!(code_table_start(&p, &[&computed, &fixed_after], 0), 8);
    // A load at a fixed offset inside the instructions keeps the start.
    assert_eq!(code_table_start(&p, &[&computed, &fixed_inside], 0), 0);
    // Loads past the instructions only: from the lowest of them.
    assert_eq!(code_table_start(&p, &[&fixed_after], 12), 12);
}

/// A 128-thread group whose divergent region both reads and writes LDS. With that branch
/// taken by both halves of a wave, the program lowers to wave 32 and the LDS sites meet
/// per wave. Without the branch marked, no meet is emitted in the divergent block.
#[test]
fn half_meet_orders_a_128_thread_lds_region() {
    let words = [
        0x7E02_0281, // v_mov_b32 v1, 1
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0004, // s_cbranch_execz past the LDS pair
        0x36 << 26 | 0x0D << 18, // ds_write_b32
        1 << 8 | 1,
        0x36 << 26 | 0x36 << 18, // ds_read_b32
        2 << 24 | 1,
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        S_ENDPGM,
    ];
    let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 2,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | 2 << 1,
            threads: [128, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, true, 16).unwrap();
    let lds_blocks: Vec<usize> = p
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            b.insts.iter().any(|i| i.name() == "ds_write_b32" || i.name() == "ds_read_b32")
        })
        .map(|(i, _)| i)
        .collect();
    assert!(!lds_blocks.is_empty(), "the LDS pair did not decode");
    let branch = p
        .blocks
        .iter()
        .position(|b| b.insts.iter().any(|i| i.name() == "s_cbranch_execz"))
        .unwrap();
    let mut wide = std::collections::HashSet::new();
    wide.insert(branch);
    let st = structure::structure_wide(&p, &wide).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    super::HALF_MEET_LOOPS.with(|loops| loops.borrow_mut().clear());
    let was = super::TEST_HOST_WAVE.replace(Some(32));
    let lowered = super::with_half_meets(|| {
        lower(&Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![],
            outputs: vec![],
            prims: vec![],
            mesh_stride: 0,
        })
    });
    super::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("wave 32 with a per-wave meet");
    assert_eq!(lowered.wave_size, Some(32));
    assert!(lowered.half_meets >= 1, "the LDS region did not meet per wave");
    assert!(lowered.group_barriers >= 1, "the entry lost its group barrier");
    for b in &lds_blocks {
        assert!(
            !lowered.group_sync_blocks.contains(b),
            "a group barrier landed inside the divergent LDS block {b}"
        );
    }
    // The wait is a poll loop: the readiness compare and the poll bound, with a branch back
    // to the wait header. Without the bound a partner that never comes hangs the card.
    let loops = super::HALF_MEET_LOOPS.with(|loops| std::mem::take(&mut *loops.borrow_mut()));
    assert_eq!(loops.len() as u32, lowered.half_meets, "one poll loop per meet");
    for &(branch, back, bound) in &loops {
        assert_ne!(branch, back, "the wait block branches back to the wait header");
        assert_eq!(bound, super::MEETING_POLLS, "the poll bound");
    }
    let iuges = lowered.cmp_preds.iter().filter(|&&p| p == pred::IUGE).count();
    assert_eq!(
        iuges as u32,
        2 * lowered.half_meets,
        "the readiness and poll-bound compares"
    );
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let was = super::TEST_HOST_WAVE.replace(Some(32));
    let plain = super::with_half_meets(|| {
        lower(&Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![],
            outputs: vec![],
            prims: vec![],
            mesh_stride: 0,
        })
    });
    super::TEST_HOST_WAVE.set(was);
    match plain {
        Ok(l) => assert_eq!(l.half_meets, 0, "a meet was emitted where a half may not arrive"),
        Err(e) => {
            let crate::ShaderError::Unsupported { what, .. } = e else {
                panic!("unexpected {e}");
            };
            assert!(
                what == "a half-meet where not every lane runs"
                    || what == "no wave32 lowering for this wave64 program"
                    || what.ends_with("where not every lane runs"),
                "unexpected refusal: {what}"
            );
        }
    }
}

#[test]
fn whole_wave_sections_reject_side_effects() {
    let save = 0xBE86_3DC1; // s_or_saveexec_b32 s6, -1
    let restore = 0xBEFE_0306; // s_mov_b32 exec_lo, s6
    let barrier = [0xBF8A_0000]; // s_barrier
    let store = [0xE070_0000, 0x8002_0000]; // buffer_store_dword v0, off, s[8:11], 0
    let mov = 0x7E00_0301; // v_mov_b32 v0, v1
    let load_lds = [0xE031_0000, 0x8002_0000]; // buffer_load_dword to LDS

    for effect in [barrier.as_slice(), store.as_slice()] {
        let outside = [&[mov, save, restore], effect].concat();
        lowers_valu(&outside).unwrap();

        let inside = [&[mov, save], effect, &[restore]].concat();
        let error = lowers_valu(&inside).expect_err("the translator cannot preserve this effect");
        assert!(
            matches!(
                error,
                crate::ShaderError::Unsupported {
                    offset: 36,
                    what: "a side effect in a whole-wave section",
                }
            ),
            "{error}"
        );
    }
    assert!(matches!(
        lowers_valu(&[mov, save, load_lds[0], load_lds[1], restore]),
        Err(crate::ShaderError::Unsupported {
            offset: 36,
            what: "a side effect in a whole-wave section",
        })
    ));
}

#[test]
fn global_loads_into_lds_are_side_effects() {
    let words: [u32; 8] = [
        0x7E04_0280, // v_mov_b32 v2, 0
        0xBE84_0380, // s_mov_b32 s4, 0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xBE86_3DC1, // s_or_saveexec_b32 s6, -1
        0xDC30_A400,
        0x0004_0002, // global_load_dword v2, s[4:5] inst_offset:1024 lds
        0xBEFE_0306, // s_mov_b32 exec_lo, s6
        S_ENDPGM,
    ];
    let code: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let program = crate::ir::build(&code, false, 256).unwrap();
    let load = &program.blocks[0].insts[4];
    assert!(matches!(load.fields, crate::gfx10::Fields::Flat { lds: true, .. }));
    assert!(super::whole_wave_side_effect(load));
}

#[test]
fn packed_pixel_inputs_find_their_second_row() {
    use super::super::container::SigElement;
    use super::half_input_partners;
    use crate::native::{PsInput, Usage};
    let entry = |row, row2, pack2| PsInput {
        usage: Usage::Generic,
        row,
        mask: 0xF,
        attr: row,
        flat: false,
        fp16: true,
        pack2,
        row2,
    };
    let element = |row| SigElement {
        name: "TEXCOORD".into(),
        index: row,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: true,
    };
    // Rows 0 and 3 pack and leave their second row out; 5 names its
    // own (6). Unnamed 16-bit rows: 1, 4, 6, 7.
    let io = StageIo::Ps {
        inputs: vec![entry(0, 0, true), entry(3, 3, true), entry(5, 6, true)],
        input_addr: 0,
        db_shader_control: 0,
        patches: vec![],
    };
    let sig: Vec<_> = [0, 1, 3, 4, 5, 6, 7].map(element).into();
    let p = half_input_partners(&io, &sig);
    assert_eq!(p.get(&0), Some(&1));
    assert_eq!(p.get(&3), Some(&4));
    assert_eq!(p.get(&5), None);
}

/// The packed pedestrian layouts of the title: an element
/// behind another one in its register follows in the first parameter
/// with a dword left, and is not a half of its register's row.
#[test]
fn packed_elements_behind_another_take_the_first_free_dword() {
    use super::super::container::SigElement;
    use super::packed_half;
    let element = |index, row, col, cols| SigElement {
        name: "TEXCOORD".into(),
        index,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col,
        cols,
        usage: 0,
        half: true,
    };
    // MS_VS_PedTransformPreSkinD_Packed 005fe88ec1bdc0c7 and its pixel
    // shader 93667197d3d05e1c: TEXCOORD6 is one value at register 4
    // column 3; parameter 3 (rows 6 and 7) carries it in dword 3.
    let sig = vec![
        element(1, 2, 0, 4),
        element(2, 3, 0, 4),
        element(4, 4, 0, 3),
        element(6, 4, 3, 1),
        element(3, 5, 0, 4),
        element(5, 6, 0, 4),
        element(7, 7, 0, 2),
        element(9, 9, 0, 3),
        element(11, 10, 0, 3),
        element(15, 12, 0, 4),
    ];
    let packs = [
        (2, Some(3)),
        (4, Some(5)),
        (6, Some(7)),
        (9, Some(10)),
        (12, None),
    ];
    let at = |a, h| packed_half(&sig, &packs, a, h);
    // Parameter 2: TEXCOORD4's three values, a zero half, TEXCOORD3.
    assert_eq!(at(4, 2), Some((4, 2)));
    assert_eq!(at(4, 3), None);
    assert_eq!(at(4, 4), Some((5, 0)));
    assert_eq!(at(4, 7), Some((5, 3)));
    // Parameter 3: TEXCOORD5, TEXCOORD7, then TEXCOORD6 alone.
    assert_eq!(at(6, 3), Some((6, 3)));
    assert_eq!(at(6, 5), Some((7, 1)));
    assert_eq!(at(6, 6), Some((4, 3)));
    assert_eq!(at(6, 7), None);
    // Parameters without such an element are as before.
    assert_eq!(at(9, 3), None);
    assert_eq!(at(9, 4), Some((10, 0)));
    assert_eq!(at(12, 3), Some((12, 3)));
    assert_eq!(at(12, 4), None);
    // The common layout (29805d23a495cdf8): TEXCOORD7 is two values at
    // register 1 columns 2-3; parameter 0 is TEXCOORD0, TEXCOORD1,
    // TEXCOORD7.
    let sig = vec![
        element(0, 1, 0, 2),
        element(7, 1, 2, 2),
        element(1, 2, 0, 4),
        element(2, 3, 0, 4),
        element(4, 4, 0, 3),
    ];
    let packs = [(3, Some(4)), (1, Some(2))];
    let at = |a, h| packed_half(&sig, &packs, a, h);
    assert_eq!(at(1, 1), Some((1, 1)));
    assert_eq!(at(1, 2), Some((2, 0)));
    assert_eq!(at(1, 5), Some((2, 3)));
    assert_eq!(at(1, 6), Some((1, 2)));
    assert_eq!(at(1, 7), Some((1, 3)));
    assert_eq!(at(3, 6), Some((4, 2)));
    assert_eq!(at(3, 7), None);
    // A row no element holds gives nothing, as before.
    assert_eq!(packed_half(&sig, &[(8, None)], 8, 0), None);
}

/// Whether a synthetic compute program translates with these input registers.
fn lowers(words: &[u32], rsrc2: u32) -> Result<(), crate::ShaderError> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2,
            threads: [1, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, false, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
    .map(|_| ())
}

/// Lowers a compute program with the root parameters `layout` (in user
/// SGPRs from s0 on) and the used resources `used`.
pub(super) fn lower_with(
    words: &[u32],
    layout: Vec<RootParam>,
    used: Vec<UsedResource>,
) -> Result<Lowered, crate::ShaderError> {
    lower_wave(words, layout, used, false)
}

/// [`lower_with`] in wave64 if `wave64`.
fn lower_wave(
    words: &[u32],
    layout: Vec<RootParam>,
    used: Vec<UsedResource>,
    wave64: bool,
) -> Result<Lowered, crate::ShaderError> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let sgprs: u32 = layout.iter().map(|p| p.sgprs).sum();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 256,
        layout,
        used,
        io: StageIo::Cs(ComputeIo {
            // The layout's user SGPRs (at least two), 512 bytes of LDS.
            rsrc2: 1 << 15 | sgprs.max(2) << 1,
            threads: [1, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, wave64, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native).unwrap();
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
}

/// Lowers a compute program that reads a root UAV descriptor from the
/// spilled user-data table and indexes it with the lane's v0. The
/// descriptor's dword 2 is `records`, dword 3 is `word3`; `idxen` selects
/// the index-only form rather than an offset-only one.
fn lower_spilled_root_buffer(
    records: u32,
    word3: u32,
    idxen: bool,
) -> Result<Lowered, crate::ShaderError> {
    let words = vec![
        0x8703_FF01,
        0x0000_00FF, // s_and_b32 s3, s1, 0xff
        0xBE82_0300, // s_mov_b32 s2, s0
        0xF404_0001,
        0xFA00_0000, // s_load_dwordx2 s[0:1], s[2:3], 0
        0xBE80_03FF | 18 << 16,
        records, // s_mov_b32 s18, records
        0xBE80_03FF | 19 << 16,
        word3, // s_mov_b32 s19, word3
        if idxen { 0xE030_2000 } else { 0xE030_1000 },
        0x8004_0100, // buffer_load_dword v1, v0, s[16:19], idxen or offen
        0xD834_0000,
        0x0000_0100, // ds_write_b32 v0, v1
        S_ENDPGM,
    ];
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![RootParam {
            sgprs: 2,
            ..root(RootType::Descriptor, 16, 0)
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Descriptor,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 16,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | 2 << 1 | 1 << 7,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = spill::build(&native)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
}

fn iult_count(l: &Lowered) -> usize {
    l.cmp_preds.iter().filter(|&&p| p == pred::IULT).count()
}

#[test]
fn oob_select_one_checks_only_indexed_elements_past_num_records() {
    let oob_select_one = 1 << 28;
    let checked = lower_spilled_root_buffer(4, oob_select_one, true).unwrap();
    let other_mode = lower_spilled_root_buffer(4, 0, true).unwrap();
    let offset_only = lower_spilled_root_buffer(4, oob_select_one, false).unwrap();
    assert_eq!(
        iult_count(&checked),
        iult_count(&other_mode) + 1,
        "OOB_SELECT 1 idxen adds the element check"
    );
    assert_eq!(
        iult_count(&checked),
        iult_count(&offset_only) + 1,
        "an offset-only access has no element to check"
    );
    // The out-of-range address and its high half are replaced with zero.
    assert_eq!(checked.selects, other_mode.selects + 2);
    assert_eq!(checked.selects, offset_only.selects + 2);
}

/// Lowers a compute program that reads a root SRV descriptor from the
/// spilled user-data table (`s_buffer_load_dword s8, s[16:19], offset`),
/// the dword written to LDS so the load is not dead.
fn lower_root_srv(offset: u32) -> Result<Lowered, crate::ShaderError> {
    let words = vec![
        0x8703_FF01,
        0x0000_00FF, // s_and_b32 s3, s1, 0xff
        0xBE82_0300, // s_mov_b32 s2, s0
        0xF404_0001,
        0xFA00_0000, // s_load_dwordx2 s[0:1], s[2:3], 0
        0xBE80_03FF | 18 << 16,
        0, // s_mov_b32 s18, 0
        0xBE80_03FF | 19 << 16,
        0, // s_mov_b32 s19, 0
        0xF420_0208,
        0xFA00_0000 | offset, // s_buffer_load_dword s8, s[16:19], offset
        0x7E00_0280,         // v_mov_b32 v0, 0
        0x7E02_0208,         // v_mov_b32 v1, s8
        0xD834_0000,
        0x0000_0100, // ds_write_b32 v0, v1
        S_ENDPGM,
    ];
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![RootParam {
            sgprs: 2,
            ..root(RootType::Descriptor, 16, 0)
        }],
        used: vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Descriptor,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 16,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | 2 << 1 | 1 << 7,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = spill::build(&native)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
}

/// The dword at offset 4 of a structure's header is its size in 64-byte
/// nodes: `lvinux-gpu`'s `memory.rs` `packed_len` reads the same dword as
/// `(nodes + 1) * 64` bytes and refuses a structure past `PACKED` (64 MiB),
/// so a real count is below `STRUCTURE_NODES`. This pins the clamp's value
/// to the producer's arithmetic: a 1 MiB structure counts 16,384 nodes, not
/// 1,048,576, and must be kept.
#[test]
fn a_structures_header_size_is_a_count_of_64_byte_nodes() {
    const PACKED: u64 = 64 << 20;
    let nodes = |bytes: u64| bytes.div_ceil(64);
    assert_eq!(
        u64::from(super::STRUCTURE_NODES),
        PACKED / 64,
        "the clamp is the node ceiling, not a byte one"
    );
    // The most a real header can count, and the two calibrations in this
    // file: 14 MiB (the greatest seen) and 1 MiB (the review's size).
    assert!(PACKED / 64 - 1 < u64::from(super::STRUCTURE_NODES));
    assert!(nodes(14 << 20) < u64::from(super::STRUCTURE_NODES));
    assert_eq!(nodes(1 << 20), 16_384);
    assert!(nodes(1 << 20) < u64::from(super::STRUCTURE_NODES));
}

/// The clamp is emitted for the size dword (offset 4) of a structure read
/// through a root view, and only there: the compare that zeroes a count no
/// packed structure can have. `LVINUX_BVH_BOUNDS=0` takes it away with the
/// bounds.
#[test]
fn the_structure_size_dword_is_clamped_at_offset_four() {
    assert!(super::super::builder_bounds(), "the clamp is on the default path");
    let size = lower_root_srv(4).unwrap();
    let first = lower_root_srv(0).unwrap();
    let beyond = lower_root_srv(8).unwrap();
    assert_eq!(
        iult_count(&size),
        iult_count(&first) + 1,
        "the size dword carries the clamp's compare"
    );
    assert_eq!(size.selects, first.selects + 1, "and its zero");
    assert_eq!(
        iult_count(&size),
        iult_count(&beyond) + 1,
        "another dword carries neither"
    );
    assert_eq!(size.selects, beyond.selects + 1);
}

/// Lowers a compute program whose global accesses go by an address from a
/// root constant, which `resource::track` places in title memory
/// (`resource::MEMORY`): `v0` and `v1` (the lane's address) are that
/// constant, then `body`.
fn lower_memory(body: &[u32]) -> Result<Lowered, crate::ShaderError> {
    let mut words = vec![
        0x7E00_0200, // v_mov_b32 v0, s0
        0x7E02_0200, // v_mov_b32 v1, s0
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    lower_with(&words, vec![root(RootType::Constants, 0, 0)], vec![])
}

/// A byte or half load from title memory reads the dword it sits in, with
/// its mask 1, as the root path's own read does, and takes the field out of
/// it: shifted down by the address's place in the dword (its low two bits
/// times 8) and extended from the field's top bit (the sign for `sbyte` and
/// `sshort`, zeroes for `ubyte` and `ushort`).
fn inspect_a_sub_dword_load(
    m: &super::super::bitcode::Module,
    p: &ir::Program,
    vals: &std::collections::HashMap<ir::Value, super::Val>,
) {
    use super::super::bitcode::Bin;
    let reads: Vec<_> = m.call_args("dx.op.rawBufferLoad.f32").collect();
    let data = reads.last().expect("a data read");
    assert_eq!(
        m.int_value(data[4]),
        Some(1),
        "one dword read with mask 1: the byte or half sits in it"
    );
    let load = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .find(|i| i.name().starts_with("global_load_"))
        .expect("the load instruction");
    let name = load.name();
    let (width, signed) = match name.strip_prefix("global_load_") {
        Some("ubyte") => (8u32, false),
        Some("sbyte") => (8, true),
        Some("ushort") => (16, false),
        Some("sshort") => (16, true),
        other => panic!("{name}: not a byte or half load ({other:?})"),
    };
    let (_, dst) = load.writes.first().copied().expect("the load's destination");
    let super::Val::I32(x) = vals[&dst] else {
        panic!("{name}: no value left for the load")
    };
    // The field extended from its top bit: shift down to it, back up, extend.
    let left = i64::from(32 - width);
    let (op, up, back) = m.bin_operands(x).expect("the field extended");
    assert_eq!(
        op,
        if signed { Bin::AShr } else { Bin::LShr },
        "{name}: the field extended {}",
        if signed { "from its sign bit" } else { "with zeroes" }
    );
    assert_eq!(m.int_value(back), Some(left), "{name}: from the field's top bit");
    let (op, down, up2) = m.bin_operands(up).expect("the field shifted back up");
    assert_eq!(op, Bin::Shl, "{name}");
    assert_eq!(m.int_value(up2), Some(left), "{name}");
    // Shifted down by the address's place in the dword: (address & 3) * 8.
    let (op, dword, shift) = m.bin_operands(down).expect("the field shifted down");
    assert_eq!(op, Bin::LShr, "{name}");
    assert!(m.int_value(dword).is_none(), "{name}: the field comes from the dword read");
    let (op, place, three) = m.bin_operands(shift).expect("the field's place in the dword");
    assert_eq!(op, Bin::Shl, "{name}");
    assert_eq!(m.int_value(three), Some(3), "{name}: a place is low bits times 8");
    let (op, _, low_two) = m.bin_operands(place).expect("the address's low two bits");
    assert_eq!(op, Bin::And, "{name}");
    assert_eq!(m.int_value(low_two), Some(3), "{name}");
    // A known address: byte 2 of the dword is 16 bits up.
    assert_eq!(m.address_value(place, &[2]), Some(2), "{name}: address 2");
    assert_eq!(m.address_value(shift, &[2]), Some(16), "{name}: byte 2 is 16 bits up");
}

/// `global_load_ubyte/sbyte/ushort/sshort` through a title-memory address
/// are lowered, not refused: the console's byte and half global loads, read
/// as the root path reads them.
#[test]
fn byte_and_half_loads_from_title_memory_read_their_dword() {
    for (opcode, form) in [
        (0x008u32, "ubyte"),
        (0x009, "sbyte"),
        (0x00a, "ushort"),
        (0x00b, "sshort"),
    ] {
        INSPECT_VALUES.set(Some(inspect_a_sub_dword_load));
        lower_memory(&[
            0xDC00_8000 | opcode << 18,
            0x027D_0000, // global_load_<form> v2, v[0:1], off
            0xD834_0000,
            0x0000_0200, // ds_write_b32 v0, v2
        ])
        .unwrap_or_else(|e| panic!("global_load_{form} from title memory: {e}"));
        assert!(INSPECT_VALUES.get().is_none(), "{form}: the hook did not fire");
    }
}

/// The `_d16` forms stay refused on title memory, as `flat` refuses them on
/// the root path (they fill one half of the result and keep the other).
#[test]
fn the_d16_forms_stay_refused_on_title_memory() {
    for opcode in 0x020u32..=0x025 {
        let e = lower_memory(&[
            0xDC00_8000 | opcode << 18,
            0x027D_0000, // a global_load_*_d16 form
            0xD834_0000,
            0x0000_0200, // ds_write_b32 v0, v2 (consumes the result)
        ])
        .err()
        .expect("a d16 load stays refused");
        assert!(
            matches!(e, crate::ShaderError::Unsupported { what, .. } if what.contains("d16")),
            "{opcode:#05x}: {e}"
        );
    }
}

/// The `_addtid` forms stay refused on title memory: the console adds the
/// lane index to the address, which this path does not compute (`flat`
/// refuses them on the root path too).
#[test]
fn the_addtid_forms_stay_refused_on_title_memory() {
    for (opcode, form) in [(0x016u32, "load"), (0x017, "store")] {
        let body: &[u32] = if form == "load" {
            &[
                0xDC00_8000 | opcode << 18,
                0x027D_0000, // global_load_dword_addtid v2, v[0:1], off
                0xD834_0000,
                0x0000_0200, // ds_write_b32 v0, v2 (consumes the result)
            ]
        } else {
            &[
                0x7E04_0281, // v_mov_b32 v2, 1
                0xDC00_8000 | opcode << 18,
                0x007D_0200, // global_store_dword_addtid v[0:1], v2, off
            ]
        };
        let e = lower_memory(body)
            .err()
            .unwrap_or_else(|| panic!("global_{form}_dword_addtid lowered"));
        assert!(
            matches!(e, crate::ShaderError::Unsupported { what, .. } if what.contains("addtid")),
            "{form}: {e}"
        );
    }
}

/// A byte or half store writes its field into the dword holding it: the
/// dword is read, the field masked in at its place and the dword written
/// back, the other bytes as read.
fn inspect_a_sub_dword_store_field(m: &super::super::bitcode::Module, field: i64) {
    use super::super::bitcode::Bin;
    // The directory's note for a page without a copy is a store too; the
    // data's is the one whose value is computed (the field put in).
    let store = m
        .call_args("dx.op.rawBufferStore.i32")
        .find(|args| matches!(m.bin_operands(args[4]), Some((Bin::Or, _, _))))
        .expect("one dword written back, the field put in");
    let new = store[4];
    // The dword written back is read first, from the same view handle and
    // byte the store writes: a read that was skipped leaves no such load.
    assert!(
        m.call_args("dx.op.rawBufferLoad.f32")
            .any(|args| args[1] == store[1] && args[2] == store[2]),
        "the dword read first"
    );
    let (op, a, b) = m.bin_operands(new).unwrap();
    assert_eq!(op, Bin::Or, "the field put into the dword read");
    let (kept, val) = match m.bin_operands(a) {
        Some((Bin::And, _, _)) => (a, b),
        _ => (b, a),
    };
    let (op, old, _) = m.bin_operands(kept).expect("the dword's other bytes kept");
    assert_eq!(op, Bin::And, "the dword's other bytes kept");
    // The kept bytes are the loaded dword's: a stub that keeps a constant
    // (zero) instead of the dword the load read leaves a constant here.
    assert!(
        m.int_value(old).is_none(),
        "the dword's other bytes are the loaded dword, not a constant"
    );
    let (op, x, _) = m.bin_operands(val).expect("the field shifted to its place");
    assert_eq!(op, Bin::Shl, "the field shifted to its place");
    let (op, _, mask) = m.bin_operands(x).expect("the value masked to its width");
    assert_eq!(op, Bin::And, "the value masked to its width");
    assert_eq!(m.int_value(mask), Some(field), "the field's bits");
}

fn inspect_a_byte_store(m: &super::super::bitcode::Module) {
    inspect_a_sub_dword_store_field(m, 0xFF);
}

fn inspect_a_short_store(m: &super::super::bitcode::Module) {
    inspect_a_sub_dword_store_field(m, 0xFFFF);
}

/// `global_store_byte` and `global_store_short` to title memory are lowered
/// as the read-modify-write of the dword holding the field.
#[test]
fn byte_and_half_stores_to_title_memory_keep_the_other_bytes() {
    for (opcode, inspect, form) in [
        (0x018u32, inspect_a_byte_store as fn(&super::super::bitcode::Module), "byte"),
        (0x01a, inspect_a_short_store, "short"),
    ] {
        INSPECT_OFFSETS.set(Some(inspect));
        lower_memory(&[
            0x7E04_02FF,
            0x1234_5678, // v_mov_b32 v2, 0x12345678
            0xDC00_8000 | opcode << 18,
            0x007D_0200, // global_store_<form> v[0:1], v2, off
        ])
        .unwrap_or_else(|e| panic!("global_store_{form} to title memory: {e}"));
        assert!(INSPECT_OFFSETS.get().is_none(), "{form}: the hook did not fire");
    }
}

/// A write whose guard depends on `s_wqm` ("some lane of the quad", lowered
/// as true) would run for quad lanes the console's mask excludes: it is
/// refused, not run with different memory contents.
#[test]
fn a_write_gated_on_a_wqm_mask_is_refused() {
    let words = [
        0x7DA4_0080, // v_cmpx_eq_u32 exec_lo, v0, 0 (EXEC narrowed to a lane compare)
        0xBEFE_097E, // s_wqm_b32 exec_lo, exec_lo
        0x7E00_0280, // v_mov_b32 v0, 0
        0x7E02_0281, // v_mov_b32 v1, 1
        0xD834_0000,
        0x0000_0100, // ds_write_b32 v0, v1
        S_ENDPGM,
    ];
    let e = lower_with(&words, vec![], vec![])
        .err()
        .expect("a WQM-gated write is refused");
    assert!(
        matches!(
            e,
            crate::ShaderError::Unsupported {
                what: "a write gated on a WQM mask",
                ..
            }
        ),
        "{e}"
    );
}

/// A read under a WQM mask stays allowed (derivatives need it), and a
/// write after the exact mask is restored is exact again.
#[test]
fn a_read_under_a_wqm_mask_is_allowed_and_a_restore_clears_it() {
    let words = [
        0x7DA4_0080, // v_cmpx_eq_u32 exec_lo, v0, 0
        0xBE86_037E, // s_mov_b32 s6, exec_lo
        0xBEFE_097E, // s_wqm_b32 exec_lo, exec_lo
        0x7E00_0280, // v_mov_b32 v0, 0
        0xD8D8_0000,
        0x0200_0000, // ds_read_b32 v2, v0
        0xBEFE_0306, // s_mov_b32 exec_lo, s6
        0x7E04_0281, // v_mov_b32 v2, 1
        0xD834_0000,
        0x0000_0200, // ds_write_b32 v0, v2
        S_ENDPGM,
    ];
    lower_with(&words, vec![], vec![])
        .expect("a read under a WQM mask, then a write under the restored one");
}

/// The atoms keep the dependence, so `s_and_b32 exec_lo, exec_lo, s6` with
/// `s6` the exact mask reduces `(a | quad) & a` to `a` and the following
/// write checks clean: the refusal is for a mask that stays quad-wide.
#[test]
fn an_and_with_the_exact_mask_takes_the_quad_out_of_the_guard() {
    let words = [
        0x7DA4_0080, // v_cmpx_eq_u32 exec_lo, v0, 0
        0xBE86_037E, // s_mov_b32 s6, exec_lo
        0xBEFE_097E, // s_wqm_b32 exec_lo, exec_lo
        0x877E_067E, // s_and_b32 exec_lo, exec_lo, s6 (the exact mask)
        0x7E00_0280, // v_mov_b32 v0, 0
        0x7E02_0281, // v_mov_b32 v1, 1
        0xD834_0000,
        0x0000_0100, // ds_write_b32 v0, v1
        S_ENDPGM,
    ];
    lower_with(&words, vec![], vec![]).expect("(a | quad) & a is a");
}

/// Root parameter `slot` in user SGPRs from `user_data` on.
fn root(root: RootType, user_data: u8, slot: u8) -> RootParam {
    RootParam {
        root,
        table_offset_dwords: 0,
        sgprs: if root == RootType::Descriptor { 2 } else { 1 },
        base_register: 0,
        user_data,
        slot,
    }
}

#[test]
fn scalar_table_load_uses_the_base_index_and_computed_soffset() {
    // User data: table byte base 160, base index 2, soffset index 3.
    INSPECT_OFFSETS.set(Some(|m| {
        let slots: Vec<_> = m
            .call_args("dx.op.createHandleFromHeap")
            .map(|args| m.address_value(args[1], &[160, 2, 3]))
            .collect();
        // The loads' handle, and since #559 the size query's own one at the same index.
        assert!(!slots.is_empty());
        assert!(slots.iter().all(|&s| s == Some((160 + (2 << 5) + (3 << 5) + 32) >> 5)), "{slots:?}");
    }));
    lower_with(
        &resource::tests::TWO_TERM_TABLE_LOAD,
        vec![
            root(RootType::Table, 0, 0),
            RootParam {
                sgprs: 2,
                ..root(RootType::Constants, 1, 1)
            },
        ],
        vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }],
    )
    .unwrap();
    assert!(INSPECT_OFFSETS.get().is_none());
}

/// A scalar load at an offset of 4k+2 reads the dword the console reads:
/// the final address loses its two low bits (RDNA2 ISA 7).
#[test]
fn scalar_load_clears_the_two_low_address_bits() {
    let words = [
        0xF400_0180,
        0xFA00_0012, // s_load_dword s6, s[0:1], 0x12
        0xBF8C_007F, // s_waitcnt lgkmcnt(0)
        0x7E02_0206, // v_mov_b32 v1, s6
        0xD834_0000,
        0x0000_0100, // ds_write_b32 v0, v1
        S_ENDPGM,
    ];
    INSPECT_OFFSETS.set(Some(|m| {
        let loads: Vec<_> = m.call_args("dx.op.rawBufferLoad.f32").collect();
        // The first read is the page directory's; the last one is the title's data.
        assert!(m.clears_low_bits(loads.last().unwrap()[2]));
    }));
    lower_with(
        &words,
        vec![RootParam {
            sgprs: 2,
            ..root(RootType::Constants, 0, 0)
        }],
        vec![],
    )
    .unwrap();
    assert!(INSPECT_OFFSETS.get().is_none());
}

#[test]
fn global_load_adds_the_root_view_index_and_computed_vgpr_offset() {
    let words = [
        0x8F06_8202, // s_lshl_b32 s6, s2, 2
        0x8004_0600, // s_add_u32 s4, s0, s6
        0x8205_8001, // s_addc_u32 s5, s1, 0
        0x7E02_0203, // v_mov_b32 v1, s3
        0x3402_0282, // v_lshlrev_b32 v1, 2, v1
        0xDC30_800C,
        0x0204_0001, // global_load_dword v2, v1, s[4:5] offset:12
        0xD834_0000,
        0x0000_0200, // ds_write_b32 v0, v2
        S_ENDPGM,
    ];
    INSPECT_OFFSETS.set(Some(|m| {
        let bytes: Vec<_> = m
            .call_args("dx.op.rawBufferLoad.f32")
            .map(|args| m.address_value(args[2], &[0, 0, 7, 11]))
            .collect();
        assert_eq!(bytes, [Some((7 << 2) + (11 << 2) + 12)]);
    }));
    let lowered = lower_with(
        &words,
        vec![
            root(RootType::Descriptor, 0, 0),
            RootParam {
                sgprs: 2,
                ..root(RootType::Constants, 2, 1)
            },
        ],
        vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Descriptor,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }],
    )
    .unwrap();
    assert_eq!(lowered.root_srvs, [0]);
    assert!(INSPECT_OFFSETS.get().is_none());
}

/// Lowers a one-thread compute program that copies four root constants
/// (s0..s3) into v1..v4, runs `body`, and stores v0 to a raw buffer from a
/// descriptor table, so the vector instructions in `body` have an effect.
fn lowers_valu(body: &[u32]) -> Result<(), crate::ShaderError> {
    lower_valu(body).map(|_| ())
}

fn lower_valu(body: &[u32]) -> Result<Lowered, crate::ShaderError> {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202, // s_load_dwordx4 s[8:11], s[4:5], 0
        0xFA00_0000,
    ];
    // v_mov_b32 v1..v4, s0..s3
    words.extend((0..4u32).map(|i| 0x7E00_0200 | (i + 1) << 17 | i));
    words.extend_from_slice(body);
    words.extend_from_slice(&[
        0xE070_0000, // buffer_store_dword v0, off, s[8:11], 0
        0x8002_0000,
        S_ENDPGM,
    ]);
    let constants = RootParam {
        sgprs: 4,
        ..root(RootType::Constants, 0, 0)
    };
    let buffer = UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 1,
    };
    lower_with(
        &words,
        vec![constants, root(RootType::Table, 4, 1)],
        vec![buffer],
    )
}

#[test]
fn whole_wave_round_mode_changes_the_later_conversion() {
    let save = 0xBE86_3DC1;
    let restore = 0xBEFE_0306;
    let convert = 0x7E00_1501; // v_cvt_f16_f32 v0, v1
    let rtz = 0xBFA4_000C;
    let nearest = 0xBFA4_0000;
    let toward_zero = lower_valu(&[save, rtz, restore, convert]).unwrap().dxil;
    let round_to_nearest = lower_valu(&[save, nearest, restore, convert]).unwrap().dxil;
    assert_ne!(toward_zero, round_to_nearest);
}

#[test]
fn the_24_bit_multiplies_lower_both_halves() {
    // VOP2 `op v0, v1, v2`: v_mul_i32_i24 and v_mul_u32_u24 (the low
    // dword) and v_mul_hi_i32_i24 and v_mul_hi_u32_u24 (the high one).
    for op in [0x09u32, 0x0A, 0x0B, 0x0C] {
        let word = op << 25 | 2 << 9 | 0x101;
        lowers_valu(&[word]).unwrap_or_else(|e| panic!("VOP2 {op:#x}: {e}"));
    }
}

#[test]
fn buffer_cache_invalidations_lower_as_no_ops() {
    // MUBUF opcode 0x071/0x072 with no data operand: the title asks the
    // host to invalidate its cached view of a buffer.
    assert!(lowers(&[0xE1C4_0000, 0, S_ENDPGM], 0).is_ok(), "buffer_gl0_inv");
    assert!(lowers(&[0xE1C8_0000, 0, S_ENDPGM], 0).is_ok(), "buffer_gl1_inv");
}

#[test]
fn sums_of_absolute_differences_lower() {
    // VOP3 `op v0, v1, v2, v3`: v_sad_u8, v_sad_hi_u8, v_sad_u16,
    // v_sad_u32 and v_msad_u8.
    for op in [0x15Au32, 0x15B, 0x15C, 0x15D, 0x171] {
        let words = [0xD400_0000 | op << 16, 0x101 | 0x102 << 9 | 0x103 << 18];
        lowers_valu(&words).unwrap_or_else(|e| panic!("VOP3 {op:#x}: {e}"));
    }
}

#[test]
fn a_scalar_carry_chain_reaches_the_select() {
    // The high dword of a 64-bit add or subtract, then a select on the
    // carry (borrow) the high half leaves in SCC, and a branch on it
    // (only code with an effect needs its operands).
    let add = [
        0xBE80_03C1, // s_mov_b32 s0, -1
        0xBE81_0380, // s_mov_b32 s1, 0
        0x8000_8100, // s_add_u32 s0, s0, 1
        0x8201_8001, // s_addc_u32 s1, s1, 0
        0x8502_0001, // s_cselect_b32 s2, s1, s0
        0xBF07_8002, // s_cmp_lg_u32 s2, 0
        0xBF85_0001, // s_cbranch_scc1 -> s_endpgm
        0xBE83_0380, // s_mov_b32 s3, 0
        S_ENDPGM,
    ];
    let sub = [
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0380, // s_mov_b32 s1, 0
        0x8080_8100, // s_sub_u32 s0, s0, 1
        0x8281_8001, // s_subb_u32 s1, s1, 0
        0x8502_0001, // s_cselect_b32 s2, s1, s0
        0xBF07_8002, // s_cmp_lg_u32 s2, 0
        0xBF85_0001, // s_cbranch_scc1 -> s_endpgm
        0xBE83_0380, // s_mov_b32 s3, 0
        S_ENDPGM,
    ];

    for words in [add, sub] {
        lowers(&words, 0).unwrap();
    }
}

fn perm_features(selector: u32) -> u64 {
    // Synthetic compute shader:
    // v0 is the thread ID and can supply a dynamic selector.
    // Store the result in LDS to keep the permutation live.
    let words = [
        0x7E02_02FFu32,
        0x817F_34AB,
        0x7E04_02FF,
        0xFE01_56CD,
        0xD744_0003,
        257 | (258 << 9) | (selector << 18),
        0x3408_0082,
        0xD834_0000,
        0x0000_0304,
        S_ENDPGM,
    ];

    let code: Vec<u8> = words.iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();

    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15,
            threads: [64, 1, 1],
        }),
        code,
    };

    let p = ir::build(&native.code, false, 256).unwrap();

    assert!(p.blocks.iter()
        .flat_map(|b| &b.insts)
        .any(|i| i.name() == "v_perm_b32"));

    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();

    let io = io::raise(&p, &native).unwrap();

    let emitted = lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    }).unwrap();

    let container =
        crate::Container::parse(&emitted.dxil).unwrap();

    let features =
        container.part(crate::FourCC::SFI0).unwrap();

    u64::from_le_bytes(features.data.try_into().unwrap())
}

#[test]
fn perm_constant_selector_needs_no_int64() {
    assert_eq!(perm_features(128) & 0x8000, 0);
}

#[test]
fn perm_dynamic_selector_needs_no_int64() {
    assert_eq!(
        perm_features(256) & 0x8000,
        0,
        "dynamic v_perm_b32 must not require INT64"
    );
}

#[test]
fn a_descriptor_selected_by_scc_picks_its_heap_index() {
    // Two buffer descriptors loaded from the table at s0, one picked by
    // a root constant (s1) with s_cselect_b64 per half, and loaded
    // through by index and stored to LDS so the load is needed.
    let words = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], null
        0xF408_0302,
        0xFA00_0010, // s_load_dwordx4 s[12:15], s[4:5], 0x10
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0x8590_0C08, // s_cselect_b64 s[16:17], s[8:9], s[12:13]
        0x8592_0E0A, // s_cselect_b64 s[18:19], s[10:11], s[14:15]
        0xE030_2000,
        0x8004_0100, // buffer_load_dword v1, v0, s[16:19], 0 idxen
        0xD834_0000,
        0x0000_0100, // ds_write_b32 v0, v1
        S_ENDPGM,
    ];
    let layout = || vec![root(RootType::Table, 0, 0), root(RootType::Constants, 1, 1)];
    // Both are structured buffers of dwords in the table's range.
    let used = || {
        vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }]
    };
    lower_with(&words, layout(), used()).unwrap();
}

/// Tables of 2D textures at s0 and samplers at s1.
pub(super) fn texture_tables() -> (Vec<RootParam>, Vec<UsedResource>) {
    let range = |kind, user_data, slot| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: if kind == ResourceType::Sampler { 4 } else { 8 },
        user_data,
        slot,
    };
    (
        vec![root(RootType::Table, 0, 0), root(RootType::Table, 1, 1)],
        vec![
            range(ResourceType::Srv, 0, 0),
            range(ResourceType::Sampler, 1, 1),
        ],
    )
}

/// A sample whose packed offset comes from s2 (a root constant), or from
/// an instruction literal for the pixel shader's immediate-offset path.
/// Coordinates are independent constants; storing the sampled value keeps
/// the image access live without depending on a GPU or texture contents.
fn lower_sample_offsets(dim: u32, a16: bool, pixel: bool, offset: Option<u32>) {
    let mut words = vec![
        0xBE84_0300, 0xBE85_0380, // s[4:5] = texture/output table at s0
        0xBE86_0301, 0xBE87_0380, // s[6:7] = sampler table at s1
        0xF40C_0202, 0xFA00_0000, // texture descriptor to s[8:15]
        0xF408_0403, 0xFA00_0000, // sampler descriptor to s[16:19]
        0xF408_0502, 0xFA00_0040, // output descriptor to s[20:23]
    ];
    match offset {
        Some(word) => words.extend([0x7E00_02FF, word]), // v_mov_b32 v0, literal
        None => words.push(0x7E00_0202), // v_mov_b32 v0, s2
    }
    for reg in 1..=3u32 {
        // A16 packs two half coordinates per VGPR, after the whole offset word.
        let coords = if a16 { 0x3800_3800 } else { 0.5f32.to_bits() };
        words.extend([0x7E00_02FF | reg << 17, coords]);
    }
    let opcode = if pixel { 0x30 } else { 0x37 };
    words.extend([
        0xF000_0100 | opcode << 18 | dim << 3,
        0x0082_0A00 | u32::from(a16) << 30, // image_sample[_lz]_o v10, v0..., s8, s16
        0xE070_0000, 0x8005_0A00, // buffer_store_dword v10, off, s[20:23], 0
        S_ENDPGM,
    ]);
    let (mut layout, used) = texture_and_uav_tables();
    layout.push(root(RootType::Constants, 2, 2));
    if !pixel {
        lower_with(&words, layout, used).unwrap();
    } else {
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 16,
            layout,
            used,
            io: StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
        };
        let p = ir::build(&native.code, false, 16).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        lower(&Parts {
            native: &native, p: &p, st: &st, io: &io, res: &res,
            inputs: vec![], outputs: vec![], prims: vec![], mesh_stride: 0,
        }).unwrap();
    }
    assert!(INSPECT_OFFSETS.get().is_none());
}

fn inspect_computed_sample_offsets(m: &super::super::bitcode::Module, spatial: usize) {
    let samples: Vec<_> = m.call_args("dx.op.sampleLevel.f32").collect();
    assert_eq!(samples.len(), 1);
    let args = samples[0];
    // All three signed six-bit fields, including the limits, remain
    // independent. Reserved bits in each byte and bits 24..31 are ignored.
    for (packed, expected) in [
        (0x0000_0000, [0, 0, 0]),
        (0x003F_201F, [31, -32, -1]),
        (0x001F_3F20, [-32, -1, 31]),
        (0x0020_1F3F, [-1, 31, -32]),
        (0xFFFD_C2DD, [29, 2, -3]),
    ] {
        for (axis, &want) in expected.iter().enumerate().take(spatial) {
            assert_eq!(
                m.address_value(args[7 + axis], &[0, 0, packed]),
                Some(want as u32), "offset axis {axis}, packed {packed:#010x}",
            );
        }
        for &unused in &args[7 + spatial..10] {
            // An unused integer constant here is undef, rather than a
            // zero offset applied to an array slice or absent dimension.
            assert!(matches!(unused, super::super::bitcode::V::Const(_)));
            assert_eq!(m.int_value(unused), None);
        }
    }
}

/// A compute program's `image_sample` (implicit derivatives): DXIL has no
/// screen derivatives outside a pixel shader, so the gradients come from the
/// quad's lanes and the call is `sampleGrad`, not a level-0 `sampleLevel`.
/// From xmem `49fa1c3` (2026-12-05).
#[test]
fn a_compute_sample_takes_gradients_from_its_quad() {
    let mut words = vec![
        0xBE84_0300, 0xBE85_0380, // s[4:5] = texture/output table at s0
        0xBE86_0301, 0xBE87_0380, // s[6:7] = sampler table at s1
        0xF40C_0202, 0xFA00_0000, // texture descriptor to s[8:15]
        0xF408_0403, 0xFA00_0000, // sampler descriptor to s[16:19]
        0xF408_0502, 0xFA00_0040, // output descriptor to s[20:23]
        0x7E00_02FF, 0.5f32.to_bits(),  // v_mov_b32 v0, 0.5
        0x7E02_02FF, 0.25f32.to_bits(), // v_mov_b32 v1, 0.25
    ];
    words.extend([
        0xF000_0100 | 0x20 << 18 | 1 << 3,
        0x0082_0A00, // image_sample v10, v[0:1], s8, s16  (2D)
        0xE070_0000, 0x8005_0A00, // buffer_store_dword v10, off, s[20:23], 0
        S_ENDPGM,
    ]);
    let (layout, used) = texture_and_uav_tables();
    INSPECT_OFFSETS.set(Some(|m| {
        let grads: Vec<_> = m.call_args("dx.op.sampleGrad.f32").collect();
        assert_eq!(grads.len(), 1, "one sample, one sampleGrad call");
        let args = grads[0];
        // The opcode and sixteen parameters: handle, sampler, four coordinates, three
        // offsets, six gradients, clamp.
        assert_eq!(args.len(), 17, "opcode and sixteen parameters");
        assert_eq!(m.call_args("dx.op.sampleLevel.f32").count(), 0, "no level-0 sample");
        // The coordinates are f32 (the console's dwords bitcast), and the
        // gradients must be f32 too: `sampleGrad.f32`'s parameter types. An
        // i32 lane read would type each gradient and its difference as
        // integers, a signature DXIL does not have.
        let f32t = m.type_of(args[3]);
        assert_eq!(
            m.call_args("dx.op.waveReadLaneAt.f32").count(),
            6,
            "three quad lanes for each of two coordinates, read as f32"
        );
        assert_eq!(
            m.call_args("dx.op.waveReadLaneAt.i32").count(),
            0,
            "no integer read of a coordinate"
        );
        // Each gradient is one quad lane's coordinate minus another's: both sides
        // come from a lane of this lane's quad, not from the lane's own value.
        // (A call's arguments start with its opcode: `[opcode, value, lane]`.)
        let lanes: Vec<_> = m
            .call_args("dx.op.waveReadLaneAt.f32")
            .map(|args| args[2])
            .collect();
        assert_eq!(lanes.len(), 6, "three quad lanes for each of two coordinates");
        for lane in &lanes {
            assert!(m.clears_low_bits(*lane), "lane {lane:?} is not of a quad base");
        }
        // The gradients a 2D sample has are computed (from the quad's lanes); the third
        // dimension it does not have keeps the undef `sampleGrad` wants there.
        for k in [0, 1, 3, 4] {
            assert_eq!(m.type_of(args[10 + k]), f32t, "gradient {k} is f32");
            let (op, a, b) = m
                .bin_operands(args[10 + k])
                .unwrap_or_else(|| panic!("gradient {k} is computed: {:?}", args[10 + k]));
            assert_eq!(op, super::super::bitcode::Bin::Sub, "gradient {k} is a difference");
            assert_eq!(m.type_of(a), f32t, "gradient {k}'s minuend is f32");
            assert_eq!(m.type_of(b), f32t, "gradient {k}'s subtrahend is f32");
            assert!(m.is_call(a, "dx.op.waveReadLaneAt.f32"), "gradient {k} reads a lane");
            assert!(m.is_call(b, "dx.op.waveReadLaneAt.f32"), "gradient {k} reads a lane");
        }
        for k in [2, 5] {
            assert!(matches!(args[10 + k], super::super::bitcode::V::Const(_)));
            assert_eq!(m.int_value(args[10 + k]), None, "absent gradient {k} is undef");
            assert_eq!(m.type_of(args[10 + k]), f32t, "absent gradient {k} is f32 undef");
        }
        // No `_cl`: the clamp is undef; no `_o`: the texel offsets are zero.
        assert_eq!(m.int_value(args[16]), None);
        for axis in 0..2 {
            assert_eq!(m.int_value(args[7 + axis]), Some(0), "offset axis {axis}");
        }
    }));
    let l = lower_with(&words, layout, used).unwrap();
    assert!(l.wave_ops, "the quad's lanes are a wave operation");
    assert!(INSPECT_OFFSETS.get().is_none(), "the inspection hook did not fire");
}

/// `s_lshl1_add_u32`..`s_lshl4_add_u32` set SCC to the 32-bit unsigned
/// carry-out of `(a << shift) + b`: a bit shifted out of `a`, or a wrap in
/// the add. The old fold compared the result with zero, so an address whose
/// low dword came out zero took the other CSELECT arm; xmem's blur reads SCC
/// here to extend a packed coordinate (upstream `49fa1c3`, 2026-12-05).
#[test]
fn a_shift_add_sets_scc_from_its_carry() {
    use super::super::bitcode::Bin;
    for op in [0x02e_u32, 0x02f, 0x030, 0x031] {
        // s_lshlN_add_u32 s6, s2, s3: 0x80000000 << N is N bits shifted out.
        let shift_add = 0x8000_0000 | op << 23 | 6 << 16 | 3 << 8 | 2;
        let words = [
            0xBE84_0300, 0xBE85_0380, // s[4:5] = texture/output table at s0
            0xF408_0502, 0xFA00_0040, // output descriptor to s[20:23]
            0xBE82_03FF, 0x8000_0000, // s_mov_b32 s2, 0x80000000
            0xBE83_0380,              // s_mov_b32 s3, 0
            shift_add,                // s_lshlN_add_u32 s6, s2, s3
            0x8507_8081,              // s_cselect_b32 s7, 1, 0  (SCC ? 1 : 0)
            0x7E00_0206,              // v_mov_b32 v0, s6
            0x7E02_0207,              // v_mov_b32 v1, s7
            0xE070_0000, 0x8005_0000, // buffer_store_dword v0, off, s[20:23], 0
            0xE070_0002, 0x8005_0001, // buffer_store_dword v1, off, s[20:23], 0
            S_ENDPGM,
        ];
        let (layout, used) = texture_and_uav_tables();
        INSPECT_OFFSETS.set(Some(|m| {
            assert_eq!(m.cmp_count(pred::NE), 1, "the bits shifted out of `a`");
            assert_eq!(m.cmp_count(pred::IULT), 1, "the wrap of the add");
            assert_eq!(m.bin_count(Bin::Or), 1, "either one carries");
            assert_eq!(m.select_count(), 1, "the carry picks the CSELECT's arm");
        }));
        lower_with(&words, layout, used).unwrap();
        assert!(INSPECT_OFFSETS.get().is_none(), "the inspection hook did not fire");
    }
}

/// A pixel program's colour exports under one EXEC that is not every lane:
/// each export discards the lanes outside its guard rather than refusing the
/// program. The console writes a pixel only where a lane reaches the export
/// with its EXEC bit set. Both exports share the one mask, so a lane the first
/// discards is outside the last too; an export under a different mask keeps
/// the refusal ([`exports_under_different_guards_stay_a_conditional_export`]).
/// Before, only the last export could be conditional; an earlier one failed
/// with "a conditional export".
#[test]
fn a_conditional_pixel_export_discards_the_lanes_outside_its_guard() {
    use super::super::container::SigElement;
    let words = [
        0x7E10_0280u32, // v_mov_b32 v8, 0
        0x7E06_02F2,    // v_mov_b32 v3, 1.0
        0x7C28_10F2,    // v_cmpx_gt_f32 exec_lo, 1.0, v8  (EXEC narrowed)
        0xF800_100F,    // exp mrt0, v3, v3, v3, v3
        0x0303_0303,
        0xF800_181F, // exp mrt1, v3, v3, v3, v3 done vm
        0x0303_0303,
        S_ENDPGM,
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
    let p = ir::build(&native.code, false, 16).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let target = |row: u32| SigElement {
        name: "SV_Target".into(),
        index: row,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    };
    INSPECT_OFFSETS.set(Some(|m| {
        assert_eq!(
            m.call_args("dx.op.discard").count(),
            2,
            "one discard before each guarded export"
        );
        assert_eq!(
            m.call_args("dx.op.storeOutput.f32").count(),
            8,
            "both exports written, four channels each"
        );
    }));
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![target(0), target(1)],
        prims: vec![],
        mesh_stride: 0,
    })
    .unwrap();
    assert!(INSPECT_OFFSETS.get().is_none(), "the inspection hook did not fire");
}

/// Two exports under different EXEC masks: a lane the first export would
/// discard can still be inside the second's, so the earlier export keeps the
/// old refusal rather than lose that write ("a conditional export"). The
/// fixture is the one above with a second, different compare (`lt` for `gt`)
/// between the exports.
#[test]
fn exports_under_different_guards_stay_a_conditional_export() {
    use super::super::container::SigElement;
    let words = [
        0x7E10_0280u32, // v_mov_b32 v8, 0
        0x7E06_02F2,    // v_mov_b32 v3, 1.0
        0x7C28_10F2,    // v_cmpx_gt_f32 exec_lo, 1.0, v8  (the first mask)
        0xF800_100F,    // exp mrt0, v3, v3, v3, v3
        0x0303_0303,
        0x7C22_10F2, // v_cmpx_lt_f32 exec_lo, 1.0, v8  (a different mask)
        0xF800_181F, // exp mrt1, v3, v3, v3, v3 done vm
        0x0303_0303,
        S_ENDPGM,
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
    let p = ir::build(&native.code, false, 16).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let target = |row: u32| SigElement {
        name: "SV_Target".into(),
        index: row,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    };
    match lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![target(0), target(1)],
        prims: vec![],
        mesh_stride: 0,
    }) {
        Err(crate::ShaderError::Unsupported { what, .. }) => {
            assert_eq!(what, "a conditional export")
        }
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("two masks lowered"),
    }
}

/// The `!e.done` exemption: an unguarded export followed by a guarded last
/// one (`done`) is safe. The last export writes under the narrowed EXEC and
/// nothing follows it that a lane outside the guard could lose, so it keeps
/// its own mask. The refusal for a guarded export with a different mask
/// elsewhere must not apply to it: without the exemption this pair is
/// refused ("a conditional export").
#[test]
fn an_unguarded_export_then_a_guarded_last_one_lowers() {
    use super::super::container::SigElement;
    let words = [
        0x7E10_0280u32, // v_mov_b32 v8, 0
        0x7E06_02F2,    // v_mov_b32 v3, 1.0
        0xF800_100F,    // exp mrt0, v3, v3, v3, v3  (unguarded)
        0x0303_0303,
        0x7C28_10F2, // v_cmpx_gt_f32 exec_lo, 1.0, v8  (EXEC narrowed)
        0xF800_181F, // exp mrt1, v3, v3, v3, v3 done vm  (guarded, last)
        0x0303_0303,
        S_ENDPGM,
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
    let p = ir::build(&native.code, false, 16).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let target = |row: u32| SigElement {
        name: "SV_Target".into(),
        index: row,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    };
    INSPECT_OFFSETS.set(Some(|m| {
        assert_eq!(
            m.call_args("dx.op.discard").count(),
            1,
            "only the guarded export discards the lanes outside its mask"
        );
        assert_eq!(
            m.call_args("dx.op.storeOutput.f32").count(),
            8,
            "both exports written, four channels each"
        );
    }));
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![target(0), target(1)],
        prims: vec![],
        mesh_stride: 0,
    })
    .unwrap();
    assert!(INSPECT_OFFSETS.get().is_none(), "the inspection hook did not fire");
}

#[test]
fn computed_3d_sample_offsets_keep_all_three_signed_fields() {
    for a16 in [false, true] {
        INSPECT_OFFSETS.set(Some(|m| inspect_computed_sample_offsets(m, 3)));
        lower_sample_offsets(2, a16, false, None);
    }
}

#[test]
fn sample_offsets_do_not_apply_to_array_slices() {
    for a16 in [false, true] {
        INSPECT_OFFSETS.set(Some(|m| inspect_computed_sample_offsets(m, 1)));
        lower_sample_offsets(4, a16, false, None);
        INSPECT_OFFSETS.set(Some(|m| inspect_computed_sample_offsets(m, 2)));
        lower_sample_offsets(5, a16, false, None);
    }
}

#[test]
fn pixel_3d_sample_offsets_make_all_three_in_range_fields_immediate() {
    for a16 in [false, true] {
        INSPECT_OFFSETS.set(Some(|m| {
            let samples: Vec<_> = m.call_args("dx.op.sample.f32").collect();
            assert_eq!(samples.len(), 1);
            let offsets: Vec<_> = samples[0][7..10].iter().map(|&v| m.int_value(v)).collect();
            assert_eq!(offsets, [Some(-3), Some(2), Some(-1)]);
        }));
        lower_sample_offsets(2, a16, true, Some(0x003F_023D));
    }
}

#[test]
fn waterfall_loops_over_per_lane_descriptors_sample_with_each_lanes_own() {
    use crate::resource::tests::{
        WATERFALL_FETCHED_WAVE32, WATERFALL_FETCHED_WAVE64, WATERFALL_PICKED_WAVE32,
    };
    for (words, wave64) in [
        (WATERFALL_FETCHED_WAVE32, false),
        (WATERFALL_FETCHED_WAVE64, true),
        (WATERFALL_PICKED_WAVE32, false),
    ] {
        let (layout, used) = texture_tables();
        let l = lower_wave(words, layout, used, wave64).unwrap();
        // The loop's reads of the first lane became each lane's own
        // dwords: no wave operation is left.
        assert_eq!(l.nonuniform_handles, 1);
        assert!(!l.wave_ops);
    }
}

/// [`texture_tables`] with a raw buffer UAV at dword 16 of the first.
pub(crate) fn texture_and_uav_tables() -> (Vec<RootParam>, Vec<UsedResource>) {
    let (layout, mut used) = texture_tables();
    used.push(UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords: 16,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 0,
        slot: 0,
    });
    (layout, used)
}

#[test]
fn waterfall_loops_over_descriptors_joined_per_lane_sample_with_each_lanes_own() {
    use crate::resource::tests::{WATERFALL_JOINED_MIXED_WAVE32, WATERFALL_JOINED_WAVE32};
    for words in [WATERFALL_JOINED_WAVE32, WATERFALL_JOINED_MIXED_WAVE32] {
        let (layout, used) = texture_and_uav_tables();
        let l = lower_wave(words, layout, used, false).unwrap();
        // One image handle, from the join's per-lane heap index.
        assert_eq!(l.nonuniform_handles, 1);
        assert!(!l.wave_ops);
    }
}

#[test]
fn scalar_bit_tests_lower() {
    // Each tests one bit of a constant into SCC and branches on it (only
    // code with an effect needs its operands).
    let tail = [
        0xBF85_0001, // s_cbranch_scc1 -> s_endpgm
        0xBE84_0380, // s_mov_b32 s4, 0
        S_ENDPGM,
    ];
    let bit_tests: [&[u32]; 4] = [
        &[0xBE81_0387, 0xBF0C_8301], // s_mov_b32 s1, 7; s_bitcmp0_b32 s1, 3
        &[0xBE81_0387, 0xBF0D_8301], // s_mov_b32 s1, 7; s_bitcmp1_b32 s1, 3
        &[
            0xBE80_0387, // s_mov_b32 s0, 7
            0xBE81_0380, // s_mov_b32 s1, 0
            0xBF0E_8300, // s_bitcmp0_b64 s[0:1], 3
        ],
        &[
            0xBE80_0387, // s_mov_b32 s0, 7
            0xBE81_0380, // s_mov_b32 s1, 0
            0xBF0F_8300, // s_bitcmp1_b64 s[0:1], 3
        ],
    ];
    for head in bit_tests {
        let words: Vec<u32> = head.iter().chain(&tail).copied().collect();
        lowers(&words, 0).unwrap();
    }
}

#[test]
#[ignore = "ours marks joins read through joins only with LVINUX_STRICT_JOINS (40 programs stop otherwise)"]
fn a_missing_value_stays_missing_through_two_live_joins() {
    let mut words = [
        0xF490_0180,
        0,           // s_memtime s[6:7]
        0xBF06_8000, // s_cmp_eq_u32 s0, 0 (s0 = group id X)
        0xBF85_0001, // skip the first overwrite
        0xBE86_0380, // s_mov_b32 s6, 0
        0xBF06_8101, // s_cmp_eq_u32 s1, 1 (s1 = group id Y)
        0xBF85_0001, // skip the second overwrite
        0xBE86_0381, // s_mov_b32 s6, 1
        0xBF07_8006, // s_cmp_lg_u32 s6, 0
        0xBF85_0001, // use the result to branch
        0xBE83_0380,
        S_ENDPGM,
    ];
    let group_ids_xy = 3 << 7;
    // Compare to a direct read so future timestamp support works in both cases.
    let refusal = |code: &[u32]| match lowers(code, group_ids_xy) {
        Ok(()) => None,
        Err(crate::ShaderError::Unsupported { what, .. }) => Some(what),
        Err(error) => panic!("{error}"),
    };
    let direct = [&words[..2], &words[8..]].concat();
    assert_eq!(refusal(&words), refusal(&direct));
    words[8] = 0xBF07_8000; // read the group id instead; the timestamp is dead
    lowers(&words, group_ids_xy).expect("dead timestamp");
}

#[test]
fn buffer_formats_by_number() {
    // The numbers the disassembler names 8_8_8_8_UNORM, 16_16_SNORM,
    // 2_10_10_10_UNORM, 16_FLOAT, 32_32_32_32_FLOAT.
    assert_eq!(buffer_format(56), Some((&[8, 8, 8, 8][..], Numeric::Unorm)));
    assert_eq!(buffer_format(24), Some((&[16, 16][..], Numeric::Snorm)));
    assert_eq!(
        buffer_format(50),
        Some((&[10, 10, 10, 2][..], Numeric::Unorm))
    );
    assert_eq!(buffer_format(13), Some((&[16][..], Numeric::Float)));
    assert_eq!(
        buffer_format(77),
        Some((&[32, 32, 32, 32][..], Numeric::Float))
    );
    // Invalid, past the table.
    assert_eq!(buffer_format(0), None);
    assert_eq!(buffer_format(78), None);
}

#[test]
fn packed_buffer_formats_by_number() {
    // LLVM's `UfmtGFX10`: 10_11_11 is 30-36, 11_11_10 37-43,
    // 10_10_10_2 44-49. Channels from the lowest bits: R11G11B10_FLOAT
    // is 10_11_11 (Mesa), 10_10_10_2 has the 2-bit channel first.
    assert_eq!(buffer_format(30), Some((&[11, 11, 10][..], Numeric::Unorm)));
    assert_eq!(buffer_format(36), Some((&[11, 11, 10][..], Numeric::Float)));
    assert_eq!(buffer_format(37), Some((&[10, 11, 11][..], Numeric::Unorm)));
    assert_eq!(buffer_format(43), Some((&[10, 11, 11][..], Numeric::Float)));
    assert_eq!(
        buffer_format(44),
        Some((&[2, 10, 10, 10][..], Numeric::Unorm))
    );
    assert_eq!(
        buffer_format(45),
        Some((&[2, 10, 10, 10][..], Numeric::Snorm))
    );
    assert_eq!(
        buffer_format(46),
        Some((&[2, 10, 10, 10][..], Numeric::Uscaled))
    );
    assert_eq!(
        buffer_format(47),
        Some((&[2, 10, 10, 10][..], Numeric::Sscaled))
    );
    assert_eq!(
        buffer_format(48),
        Some((&[2, 10, 10, 10][..], Numeric::Uint))
    );
    assert_eq!(
        buffer_format(49),
        Some((&[2, 10, 10, 10][..], Numeric::Sint))
    );
}

/// A half's value (sign, 5-bit exponent biased 15, 10-bit mantissa), as
/// `legacyF16ToF32` widens it.
fn half(h: u32) -> f32 {
    let (s, e, m) = ((h >> 15) & 1, (h >> 10) & 31, h & 1023);
    let v = match e {
        0 => m as f32 * 2f32.powi(-24),
        31 if m == 0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1024 + m) as f32 * 2f32.powi(e as i32 - 25),
    };
    if s == 1 { -v } else { v }
}

#[test]
fn small_floats_widen_as_halves() {
    // Unsigned 11- and 10-bit floats: a 5-bit exponent biased 15 over a
    // 6- or 5-bit mantissa, no sign; values from the D3D/GL spec.
    let f11 = |x: u32| half(x << half_shift(11));
    let f10 = |x: u32| half(x << half_shift(10));
    assert_eq!(f11(0), 0.0);
    assert_eq!(f11(0x001), 2f32.powi(-20)); // smallest denormal
    assert_eq!(f11(0x03F), 63.0 * 2f32.powi(-20)); // largest denormal
    assert_eq!(f11(0x040), 2f32.powi(-14)); // smallest normal
    assert_eq!(f11(0x3C0), 1.0);
    assert_eq!(f11(0x3E0), 1.5);
    assert_eq!(f11(0x7BF), 65024.0); // largest
    assert_eq!(f11(0x7C0), f32::INFINITY);
    assert!(f11(0x7C1).is_nan());
    assert_eq!(f10(0x001), 2f32.powi(-19));
    assert_eq!(f10(0x020), 2f32.powi(-14));
    assert_eq!(f10(0x1E0), 1.0);
    assert_eq!(f10(0x3DF), 64512.0);
    assert_eq!(f10(0x3E0), f32::INFINITY);
    assert!(f10(0x3FF).is_nan());
    // A 16-bit float is a half already, sign included.
    assert_eq!(half(0xBC00 << half_shift(16)), -1.0);
}

#[test]
fn sdwa_16bit_reserved_dst_unused_is_refused() {
    for dst_sel in [4u32, 5] {
        // v_cvt_i16_f16_sdwa v1, v0 dst_sel:{WORD_0,WORD_1} dst_unused:3 (reserved);
        // ds_write_b32 v0, v1 to keep v1 live.
        let sdwa_ext = (dst_sel << 8) | (3 << 11) | (4 << 16);
        let words = [
            0x7E02_A6F9, // v_cvt_i16_f16 v1, sdwa
            sdwa_ext,
            0xD834_0000,
            0x0000_0100, // ds_write_b32 v0, v1
            S_ENDPGM,
        ];
        let err = lowers(&words, 1 << 15).expect_err("reserved dst_unused must fail");
        assert!(
            matches!(
                err,
                crate::ShaderError::Unsupported {
                    what: "an SDWA destination of a 16-bit operation",
                    ..
                }
            ),
            "unexpected error for dst_sel={dst_sel}: {err}"
        );
    }
}

#[test]
fn divergent_broadcast_quad_read_is_guarded() {
    use super::Lower;

    let words = [
        0x7E02_0281, // v_mov_b32 v1, 1
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0001, // s_cbranch_execz the one-word divergent body
        0x7E04_0282, // v_mov_b32 v2, 1
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        S_ENDPGM,
    ];
    let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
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
        code,
    };
    let p = ir::build(&native.code, false, 16).unwrap();
    let st = structure::structure(&p).unwrap();
    let all = super::all_lane_blocks(&st).expect("a structured program");
    let divergent = all.iter().position(|&a| !a).expect("a divergent block");
    let plain = all.iter().position(|&a| a).expect("a full-lane block");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let parts = Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    };
    let bad = std::collections::HashMap::new();
    let mut l = Lower::new(&parts, &bad);
    let ballot = "dx.op.waveActiveBallot";

    // A one-source broadcast in a block not every lane runs takes the guard.
    l.cur_ir = divergent;
    let x = l.s.m.i32(7);
    l.quad_read(x, [1, 1, 1, 1]);
    assert_eq!(l.s.m.call_args(ballot).count(), 1, "the broadcast skipped the guard");

    // The identity fast path in a block every lane runs stays unguarded.
    l.cur_ir = plain;
    let x = l.s.m.i32(7);
    l.quad_read(x, [0, 1, 2, 3]);
    assert_eq!(l.s.m.call_args(ballot).count(), 1, "the identity path added a guard");
}

#[test]
fn scrub_nan_uses_bitwise_iuge_and_clamp_hdr_replaces_nan_with_zero() {
    use super::Lower;
    use crate::emit::bitcode::pred;

    let words = [0x7E02_0281, S_ENDPGM];
    let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            patches: vec![],
        },
        code,
    };
    let p = ir::build(&native.code, false, 8).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let parts = Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    };
    let bad = std::collections::HashMap::new();
    let mut l = Lower::new(&parts, &bad);

    let sample = l.s.m.f32(1.5f32.to_bits());
    let zero = l.s.m.f32(0);
    let max = l.s.m.f32(super::HDR_MAX.to_bits());

    let preds_before = l.s.m.cmp_preds().len();
    let scrubbed = l.scrub_nan_value(sample);
    let scrub_preds = &l.s.m.cmp_preds()[preds_before..];
    assert!(
        !scrub_preds.contains(&pred::UGE),
        "scrub_nan must not rely on FP fcmp uge (fast-math foldable)"
    );
    assert!(
        scrub_preds.contains(&pred::IUGE),
        "scrub_nan must compare masked exponent bits via integer IUGE"
    );
    assert!(
        matches!(l.s.m.select_operands(scrubbed), Some((_, t, f)) if t == zero && f == sample),
        "scrub_nan must select 0.0 on NaN/Inf"
    );

    let preds_before_clamp = l.s.m.cmp_preds().len();
    let clamped = l.clamp_hdr_value(sample);
    let clamp_preds = &l.s.m.cmp_preds()[preds_before_clamp..];
    assert!(
        clamp_preds.contains(&pred::IUGT),
        "clamp_hdr must detect NaN via bitwise IUGT"
    );
    assert!(
        matches!(l.s.m.select_operands(clamped), Some((_, t, _)) if t == zero && t != max),
        "clamp_hdr must replace NaN with 0.0, not +65024.0"
    );
}

/// The two corrected scrubs: `LVINUX_NAN_SCRUB_INF=1` holds an infinity at
/// +/-65504 instead of 0, and `LVINUX_NAN_SCRUB_BITS=1` scrubs only the five
/// bit patterns a GPU's arithmetic makes (0x7FFFFFFF, 0x7FC00000 of either
/// sign, the two infinities), so an integer that merely reads as NaN keeps its
/// bits.
#[test]
fn scrub_nan_holds_an_infinity_and_keeps_unknown_bits() {
    use super::{Lower, TEST_NAN_SCRUB, TEST_NAN_SCRUB_BITS, TEST_NAN_SCRUB_INF};
    use crate::emit::bitcode::pred;

    let words = [0x7E02_0281, S_ENDPGM];
    let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            patches: vec![],
        },
        code,
    };
    let p = ir::build(&native.code, false, 8).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let parts = Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    };
    let bad = std::collections::HashMap::new();
    let mut l = Lower::new(&parts, &bad);

    let sample = l.s.m.f32(1.5f32.to_bits());
    let zero = l.s.m.f32(0);
    let was = (
        TEST_NAN_SCRUB.replace(Some(true)),
        TEST_NAN_SCRUB_BITS.replace(Some(true)),
        TEST_NAN_SCRUB_INF.replace(Some(true)),
    );

    // With the infinity held: NaN by IUGT, infinity by EQ, and the top select
    // still makes a NaN 0 while the infinity is replaced, not passed through.
    let preds_before = l.s.m.cmp_preds().len();
    let held = l.scrub_nan_value(sample);
    let preds = &l.s.m.cmp_preds()[preds_before..];
    assert!(preds.contains(&pred::IUGT), "an infinity is told by integer IUGT");
    assert!(preds.contains(&pred::EQ), "and by integer EQ, not an FP compare");
    let (_, then, otherwise) = l.s.m.select_operands(held).expect("a select");
    assert_eq!(then, zero, "a NaN is still made 0");
    assert_ne!(otherwise, sample, "an infinity is held, not passed through");
    let (_, held_inf, fallback) = l.s.m.select_operands(otherwise).expect("the infinity select");
    assert_eq!(fallback, sample);
    assert_ne!(held_inf, sample);

    // Without it, the old broad scrub: one IUGE that zeroes NaN, infinity and
    // every payload.
    TEST_NAN_SCRUB_INF.set(Some(false));
    let preds_before = l.s.m.cmp_preds().len();
    let scrubbed = l.scrub_nan_value(sample);
    let preds = &l.s.m.cmp_preds()[preds_before..];
    assert!(preds.contains(&pred::IUGE), "the old scrub is the broad IUGE");
    assert!(!preds.contains(&pred::EQ), "and names no bit pattern");
    assert_ne!(scrubbed, sample);

    // The bits scrub with the switch on: three equality tests (infinity, the
    // quiet NaN of either sign, all-ones) and no broad IUGE.
    TEST_NAN_SCRUB_INF.set(Some(true));
    let preds_before = l.s.m.cmp_preds().len();
    let kept = l.scrub_nan_bits(sample);
    let preds = &l.s.m.cmp_preds()[preds_before..];
    assert_eq!(
        preds.iter().filter(|&&p| p == pred::EQ).count(),
        3,
        "the five patterns, by equality"
    );
    assert!(!preds.contains(&pred::IUGE), "not every value that reads as NaN");
    let (_, then, otherwise) = l.s.m.select_operands(kept).expect("a select");
    assert_eq!(then, zero);
    assert_ne!(otherwise, sample, "an infinity is held here too");

    // Both switches off: the bits scrub falls back to `scrub_nan`, as before.
    TEST_NAN_SCRUB_BITS.set(Some(false));
    TEST_NAN_SCRUB_INF.set(Some(false));
    let preds_before = l.s.m.cmp_preds().len();
    let fallback = l.scrub_nan_bits(sample);
    let preds = &l.s.m.cmp_preds()[preds_before..];
    assert!(preds.contains(&pred::IUGE), "without the bits switch, the old scrub");
    assert!(!preds.contains(&pred::EQ));
    assert_ne!(fallback, sample);

    // Scrub off: the value is passed through untouched.
    TEST_NAN_SCRUB.set(Some(false));
    assert_eq!(l.scrub_nan_bits(sample), sample);
    assert_eq!(l.scrub_nan(sample), sample);

    TEST_NAN_SCRUB.set(was.0);
    TEST_NAN_SCRUB_BITS.set(was.1);
    TEST_NAN_SCRUB_INF.set(was.2);
}

/// An `image_gather4_l` of one channel at level 1 from a view of dimension `dim`
/// (5: a 2D array), its first texel stored so the gather stays live.
fn lower_gather_level(dim: u32) -> Result<Lowered, crate::ShaderError> {
    let mut words = vec![
        0xBE84_0300, 0xBE85_0380, // s[4:5] = texture/output table at s0
        0xBE86_0301, 0xBE87_0380, // s[6:7] = sampler table at s1
        0xF40C_0202, 0xFA00_0000, // texture descriptor to s[8:15]
        0xF408_0403, 0xFA00_0000, // sampler descriptor to s[16:19]
        0xF408_0502, 0xFA00_0040, // output descriptor to s[20:23]
    ];
    // v0, v1: the coordinates; v2: the array slice; v3: the named level.
    for (reg, value) in [(0u32, 0.5f32), (1, 0.5), (2, 1.0), (3, 1.0)] {
        words.extend([0x7E00_02FF | reg << 17, value.to_bits()]);
    }
    words.extend([
        0xF000_0100 | 0x044 << 18 | dim << 3,
        0x0082_0A00, // image_gather4_l v10, v0..v3, s8, s16
        0xE070_0000, 0x8005_0A00, // buffer_store_dword v10, off, s[20:23], 0
        S_ENDPGM,
    ]);
    let (layout, used) = texture_and_uav_tables();
    lower_with(&words, layout, used)
}

fn inspect_a_2d_array_gather_at_a_level(m: &super::super::bitcode::Module) {
    let loads: Vec<_> = m.call_args("dx.op.textureLoad.f32").collect();
    assert_eq!(loads.len(), 4, "four texels read at the level");
    for args in &loads {
        // coord2 of a 2D array load is the slice; a plain 2D view would pass undef.
        assert_ne!(args[4], args[5], "the slice is passed, not undef");
    }
    assert_eq!(
        m.call_args("dx.op.textureGather.f32").count(),
        0,
        "gathered by four texel reads"
    );
}

#[test]
fn a_2d_array_gather_at_a_level_reads_the_named_slice() {
    INSPECT_OFFSETS.set(Some(inspect_a_2d_array_gather_at_a_level));
    lower_gather_level(5).unwrap();
    assert!(INSPECT_OFFSETS.get().is_none());
}

#[test]
fn a_cube_gather_at_a_level_is_refused() {
    let Err(e) = lower_gather_level(3) else {
        panic!("a cube gather at a named level translated");
    };
    let crate::ShaderError::Unsupported { what, .. } = e else {
        panic!("unexpected {e}");
    };
    assert_eq!(what, "a gather at a named level of a resource that is not 2D");
}

/// A translation that panics, caught as a pipeline's build catches it ([`super::Restore`]).
fn panic_translation() {
    panic!("a translation that panics");
}

#[test]
fn a_panicking_translation_puts_the_half_meet_switch_back() {
    let inside = std::cell::Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_half_meets(|| {
            inside.set(super::HALF_MEETS.with(|on| on.get()));
            panic_translation();
        })
    }));
    assert!(caught.is_err());
    assert!(inside.get(), "the switch was not on inside");
    assert!(!super::HALF_MEETS.with(|on| on.get()));
}

#[test]
fn a_panicking_translation_puts_the_pair_meeting_switch_back() {
    let inside = std::cell::Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_pair_meetings(|| {
            inside.set(super::PAIR_MEETINGS.with(|on| on.get()));
            panic_translation();
        })
    }));
    assert!(caught.is_err());
    assert!(inside.get(), "the switch was not on inside");
    assert!(!super::PAIR_MEETINGS.with(|on| on.get()));
}

#[test]
fn a_panicking_translation_puts_both_local_wave_switches_back() {
    let inside = std::cell::Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_local_waves_any(|| {
            inside.set(super::LOCAL_ANY.with(|on| on.get()));
            panic_translation();
        })
    }));
    assert!(caught.is_err());
    assert!(inside.get(), "the switch was not on inside");
    assert!(!super::LOCAL_ANY.with(|on| on.get()));
    assert!(!super::LOCAL_WAVES.with(|on| on.get()));
}

#[test]
fn a_panicking_translation_puts_the_folded_switch_back() {
    let inside = std::cell::Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_folded(|| {
            inside.set(super::FOLDED.with(|on| on.get()));
            panic_translation();
        })
    }));
    assert!(caught.is_err());
    assert!(inside.get(), "the switch was not on inside");
    assert!(!super::FOLDED.with(|on| on.get()));
}

#[test]
fn a_panicking_translation_puts_the_local_wave_switch_back() {
    let inside = std::cell::Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_local_waves(|| {
            inside.set(super::LOCAL_WAVES.with(|on| on.get()));
            panic_translation();
        })
    }));
    assert!(caught.is_err());
    assert!(inside.get(), "the switch was not on inside");
    assert!(!super::LOCAL_WAVES.with(|on| on.get()));
}

#[test]
fn a_panicking_translation_puts_the_pixel_mask_switch_back() {
    let inside = std::cell::Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_pixel_mask(|| {
            inside.set(super::PIXEL_MASK.with(|on| on.get()));
            panic_translation();
        })
    }));
    assert!(caught.is_err());
    assert!(inside.get(), "the switch was not on inside");
    assert!(!super::PIXEL_MASK.with(|on| on.get()));
}

#[test]
fn a_panicking_translation_puts_the_first_half_switch_back() {
    let inside = std::cell::Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::with_first_half_pairs(|| {
            inside.set(super::FIRST_HALF_PAIRS.with(|on| on.get()));
            panic_translation();
        })
    }));
    assert!(caught.is_err());
    assert!(inside.get(), "the switch was not on inside");
    assert!(!super::FIRST_HALF_PAIRS.with(|on| on.get()));
}

/// A one-wave mesh program: entry -> D (the counts 3 and 1, and the branch
/// only thread 0 takes) -> the allocation request or a side block -> the
/// body of `emit::tests::triangle_mesh_to(4.0)` (every lane exports vertex
/// `lane` and primitive `1 << 10 | 2 << 20`). With `request` false the
/// request block moves s2 instead of the `s_sendmsg`: a shape the plan does
/// not prove.
fn mesh_program(request: bool) -> Vec<u32> {
    use crate::fold::{Asm, int, sgpr};
    // The body of `emit::tests::triangle_mesh_to`: v1 = the lane, positions
    // from its two low bits, `exp prim` and `exp pos0`, `s_endpgm`.
    const BODY: [u32; 21] = [
        0xD765_0001, 0x0001_00C1, // v_mbcnt_lo_u32_b32 v1, -1, 0
        0x3604_0281, // v_and_b32 v2, 1, v1
        0x3606_0282, // v_and_b32 v3, 2, v1
        0x7E04_0D02, // v_cvt_f32_u32 v2, v2
        0x7E06_0D03, // v_cvt_f32_u32 v3, v3
        0x1008_04FF, 0x4080_0000, // v_mul_f32 v4, 4.0, v2
        0x0608_08F3, // v_add_f32 v4, -1.0, v4
        0x100A_06FF, 0x4000_0000, // v_mul_f32 v5, 2.0, v3
        0x060A_0AF3, // v_add_f32 v5, -1.0, v5
        0x7E0C_02F0, // v_mov_b32 v6, 0.5
        0x7E0E_02F2, // v_mov_b32 v7, 1.0
        0x7E12_02FF, 1 << 10 | 2 << 20, // v_mov_b32 v9, the primitive
        0xF800_0941, 0x0000_0009, // exp prim v9, off, off, off done
        0xF800_08CF, 0x0706_0504, // exp pos0 v4, v5, v6, v7 done
        0xBF81_0000, // s_endpgm
    ];
    let mut a = Asm::default();
    let mut fix: Vec<(usize, usize)> = Vec::new();
    let jump = |a: &mut Asm, fix: &mut Vec<(usize, usize)>, name: &str, target: usize| {
        fix.push((a.words.len(), target));
        a.sopp(name, 0);
    };
    // 0: the entry, to D.
    jump(&mut a, &mut fix, "s_branch", 1);
    // D: the counts and the branch only thread 0 takes.
    a.sop1("s_mov_b32", 0, int(3));
    a.sop1("s_mov_b32", 1, int(1));
    a.sop2("s_lshl_b32", 1, sgpr(1), int(12));
    a.sop2("s_or_b32", ir::M0, sgpr(0), sgpr(1));
    a.sopc("s_cmp_eq_u32", sgpr(0), int(3));
    // 6: to the request at 8 (the side block at 7 goes to the body at 9).
    jump(&mut a, &mut fix, "s_cbranch_scc1", 8);
    jump(&mut a, &mut fix, "s_branch", 9);
    // 8: the request, or a move that leaves the shape unproven.
    if request {
        a.sopp("s_sendmsg", 9);
    } else {
        a.sop1("s_mov_b32", 2, int(0));
    }
    a.words.extend_from_slice(&BODY);
    for (at, target) in fix {
        let imm = (target as i64 - (at as i64 + 1)) as u16;
        a.words[at] = (a.words[at] & 0xFFFF_0000) | u32::from(imm);
    }
    a.words
}

/// Lowers a mesh program with the declared maxima `max_vertices` and
/// `max_primitives` and the position the body exports.
fn lower_mesh(
    words: &[u32],
    max_vertices: u32,
    max_primitives: u32,
) -> Result<Lowered, crate::ShaderError> {
    use super::super::container::SigElement;
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Ms,
        wave64: false,
        vgprs: 10,
        layout: vec![],
        used: vec![],
        io: StageIo::Ms(crate::native::MeshIo {
            outputs: vec![],
            clip_cntl: 0,
            threads: 32,
            max_vertices,
            max_primitives,
            topology: 2,
            lds_bytes: 0,
        }),
        code,
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native).unwrap();
    let position = SigElement {
        name: "SV_Position".into(),
        index: 0,
        kind: 3,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 0xF,
        half: false,
    };
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![position],
        prims: vec![],
        mesh_stride: 32,
    })
}

/// The declared maxima, as the prologue tells them. A dx.op call's first
/// argument is its opcode (`168` here), as every DXIL call's is.
fn expect_the_maxima(m: &super::super::bitcode::Module) {
    let calls: Vec<_> = m.call_args("dx.op.setMeshOutputCounts").collect();
    assert_eq!(calls.len(), 1, "one call of the counts");
    assert_eq!(m.int_value(calls[0][0]), Some(168), "the call's DXIL opcode");
    assert_eq!(m.int_value(calls[0][1]), Some(16), "the declared vertex maximum");
    assert_eq!(m.int_value(calls[0][2]), Some(8), "the declared primitive maximum");
}

/// The program's own counts (3 vertices, 1 primitive), clamped to 16 and 8.
fn expect_the_programs_counts(m: &super::super::bitcode::Module) {
    use super::super::bitcode::V;
    let calls: Vec<_> = m.call_args("dx.op.setMeshOutputCounts").collect();
    assert_eq!(calls.len(), 1, "one call of the counts");
    assert_eq!(m.int_value(calls[0][0]), Some(168), "the call's DXIL opcode");
    let count = |arg: V, want: i64, max: i64| match m.select_operands(arg) {
        Some((_, own, top)) => {
            assert_eq!(m.int_value(top), Some(max), "clamped to the declared maximum");
            assert_ne!(m.int_value(own), Some(max), "the program's own count, not the maximum");
            assert!(
                m.int_value(own).is_none() || m.int_value(own) == Some(want),
                "the program's own count: {:?}",
                m.int_value(own)
            );
        }
        None => assert_ne!(m.int_value(arg), Some(max), "the program's own count, not the maximum"),
    };
    count(calls[0][1], 3, 16);
    count(calls[0][2], 1, 8);
}

/// `LVINUX_MESH_EXACT=1`: a proven shape tells the host the counts the
/// program made for itself (3 vertices, 1 primitive), clamped to the
/// declared maxima, instead of the maxima.
#[test]
fn mesh_exact_tells_the_host_the_programs_own_counts() {
    super::super::meshexact::with_mesh_exact(true, || {
        INSPECT_OFFSETS.set(Some(expect_the_programs_counts));
        lower_mesh(&mesh_program(true), 16, 8).unwrap();
        assert!(INSPECT_OFFSETS.get().is_none(), "the inspection hook did not fire");
    });
}

/// A mesh program whose shape the plan does not prove (no allocation
/// request) keeps the declared maxima, with the switch on.
#[test]
fn an_unproven_mesh_shape_keeps_the_declared_maxima() {
    super::super::meshexact::with_mesh_exact(true, || {
        INSPECT_OFFSETS.set(Some(expect_the_maxima));
        lower_mesh(&mesh_program(false), 16, 8).unwrap();
        assert!(INSPECT_OFFSETS.get().is_none(), "the inspection hook did not fire");
    });
}

/// Without the switch, a proven shape keeps the maxima too.
#[test]
fn mesh_exact_off_keeps_the_declared_maxima() {
    super::super::meshexact::with_mesh_exact(false, || {
        INSPECT_OFFSETS.set(Some(expect_the_maxima));
        lower_mesh(&mesh_program(true), 16, 8).unwrap();
        assert!(INSPECT_OFFSETS.get().is_none(), "the inspection hook did not fire");
    });
}
