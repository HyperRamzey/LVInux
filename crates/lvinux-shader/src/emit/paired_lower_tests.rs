//! The paired form (`lower/paired.rs`, [`super::paired`]) of console wave64 compute programs on
//! a host of 32-lane waves, through [`emit`] as the shader cache calls it, with the program
//! named as `LVINUX_PAIRED_FOR` names it (the test's own list, `lower::TEST_PAIRED_FOR`):
//! which programs it takes, at what wave size and with how many group barriers, which it
//! refuses with the other forms going on, and that every program it is not asked for comes
//! out byte for byte as before. No card: the fixtures run on one in `paired_tests` (Windows),
//! where the expected values are what the console computes.
//!
//! Re-authored for this tree from the mechanism of the fork's paired tests (ProjectLeonida/
//! mandy `8d300d783`); the fixtures are this tree's own (`lds_loop_tests::tile`).

use super::*;

/// The program the tests translate (16 hex digits, as run logs name a shader).
const PROGRAM: &str = "0123456789abcdef";
/// `LVINUX_PAIRED_FOR` naming [`PROGRAM`] (by the first 8 digits, as a log line is copied).
pub(super) const NAMED: Option<&'static [&'static str]> = Some(&["01234567"]);
/// `LVINUX_PAIRED_FOR` naming another program only.
const OTHER: Option<&'static [&'static str]> = Some(&["fedcba9876543210"]);

/// What [`super::paired`] did: the wave size and group barriers of what it made, or why it
/// refused (none: it was not asked).
pub(super) type Did = Option<Result<(Option<u32>, u32), &'static str>>;

/// `native` translated by [`emit`] as [`PROGRAM`] on a host whose waves have at most
/// `host_wave` lanes, with `LVINUX_PAIRED_FOR` as `named` (None: unset), and what
/// [`super::paired`] did.
fn emitted_on(
    native: &NativeProgram,
    named: Option<&'static [&'static str]>,
    host_wave: u32,
) -> (Result<HostShader, ShaderError>, Did) {
    let p = crate::spill::build(native).expect("build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, native).expect("io::raise");
    let c = Container {
        version: (1, 0),
        parts: vec![],
        digest: [0; 16],
    };
    let host = lower::TEST_HOST_WAVE.replace(Some(host_wave));
    let list = lower::TEST_PAIRED_FOR.replace(named);
    super::TEST_PAIRED.set(None);
    let shader = lower::with_program(PROGRAM, || emit(&c, native, &p, &st, &io, &res));
    let did = super::TEST_PAIRED.take();
    lower::TEST_PAIRED_FOR.set(list);
    lower::TEST_HOST_WAVE.set(host);
    (shader, did)
}

/// [`emitted_on`] a host of 32-lane waves.
pub(super) fn emitted(native: &NativeProgram, named: Option<&'static [&'static str]>) -> (Result<HostShader, ShaderError>, Did) {
    emitted_on(native, named, 32)
}

/// `native` named: the paired form takes it with waves of 32 and `barriers` group barriers, and
/// it is another program than the one made without the name. Its translation.
fn takes(native: &NativeProgram, barriers: u32) -> HostShader {
    let (shader, did) = emitted(native, NAMED);
    assert_eq!(did, Some(Ok((Some(32), barriers))), "the paired form, waves of 32, {barriers} group barriers");
    let shader = shader.expect("the paired form's translation is the one given");
    let (plain, did) = emitted(native, None);
    assert_eq!(did, None, "the paired form is not asked for a program no one names");
    if let Ok(plain) = plain {
        assert_ne!(plain.dxil, shader.dxil, "the paired form is another program");
    }
    shader
}

/// [`lds_loop_tests::tile`]'s read, `ds_read_b32`, widened to the 64-bit read the paired form
/// does not take.
fn unsupported_lds() -> NativeProgram {
    let mut native = super::lds_loop_tests::tile(true);
    let mut words: Vec<u32> = native
        .code
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    let at = words
        .iter()
        .position(|&w| w == 0xD8D8_0000) // ds_read_b32
        .expect("the tile's ds_read_b32");
    words[at] = 0xD9D8_0000; // ds_read_b64
    native.code = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    native
}

/// The fixtures the byte-for-byte test walks.
fn fixtures() -> Vec<(&'static str, NativeProgram)> {
    vec![
        ("a wave without LDS", super::lds_loop_tests::tile(false)),
        ("a shared LDS write in a lane loop", super::lds_loop_tests::tile(true)),
        ("an LDS operation the paired form does not take", unsupported_lds()),
    ]
}

#[test]
fn the_switch_names_programs_by_their_hash() {
    let (names, left_out) = lower::parse_paired_for(Some(" 71883E40620A567A, 34992f2b+7168dd78 ,,"));
    assert_eq!(names, ["71883e40620a567a", "34992f2b", "7168dd78"]);
    assert!(left_out.is_empty());
    // (a short or odd name would take programs no one meant)
    let (names, left_out) = lower::parse_paired_for(Some("1,7188,71883e40620a567a00,not-a-hash,71883e40"));
    assert_eq!(names, ["71883e40"]);
    assert_eq!(left_out, ["1", "7188", "71883e40620a567a00", "not-a-hash"]);
    assert_eq!(lower::parse_paired_for(None), (Vec::new(), Vec::new()));
    assert_eq!(lower::parse_paired_for(Some("")), (Vec::new(), Vec::new()));
    assert!(lower::names_program(&["71883e40"], "71883e40620a567a"));
    assert!(!lower::names_program(&["71883e40"], "34992f2b65a789a5"));
    // (a translation with no program named on its thread is no one's)
    assert!(!lower::names_program(&["71883e40"], ""));
}

#[test]
fn the_lds_operations_the_paired_form_takes() {
    for name in [
        "ds_read_b32",
        "ds_write_b32",
        "ds_read2_b32",
        "ds_write2_b32",
        "ds_add_u32",
        "ds_or_b32",
        "ds_min_u32",
        "ds_max_u32",
    ] {
        assert!(lower::supports_paired_lds(name), "{name}");
    }
    // (the wider and narrower accesses, and the atomics with a returned value: later work)
    for name in [
        "ds_read_b64",
        "ds_write_b128",
        "ds_write_b8",
        "ds_add_rtn_u32",
        "ds_cmpst_b32",
        "ds_add_f32",
    ] {
        assert!(!lower::supports_paired_lds(name), "{name}");
    }
}

/// One console wave that does not touch LDS: taken with waves of 32 and no barrier.
#[test]
fn a_wave_without_lds_pairs() {
    takes(&super::lds_loop_tests::tile(false), 0);
}

/// A shared LDS write in a loop each lane leaves on its own (`lds_loop_tests`): the loop is
/// the wave's, and a group barrier before the write and the read in it.
#[test]
fn a_shared_lds_write_in_a_lane_loop() {
    takes(&super::lds_loop_tests::tile(true), 2);
}

/// An LDS operation the paired form does not take: it refuses the program, and the other
/// forms go on as for a program no one names.
#[test]
fn an_lds_operation_it_does_not_take_leaves_the_program_to_the_other_forms() {
    let native = unsupported_lds();
    let (named, did) = emitted(&native, NAMED);
    assert_eq!(did, Some(Err("an LDS operation the paired form does not take")));
    let (plain, did) = emitted(&native, None);
    assert_eq!(did, None);
    assert_eq!(named, plain);
}

/// A group that does not fill its console waves is refused, and the other forms go on.
#[test]
fn a_group_that_does_not_fill_its_waves_is_refused() {
    let mut native = super::lds_loop_tests::tile(false);
    native.io = crate::native::StageIo::Cs(crate::native::ComputeIo {
        threads: [48, 1, 1],
        rsrc2: 1 << 1,
    });
    let (named, did) = emitted(&native, NAMED);
    assert_eq!(
        did,
        Some(Err("the paired form in a thread group that does not fill its console waves"))
    );
    let (plain, _) = emitted(&native, None);
    assert_eq!(named, plain);
}

/// LDS past the group's 32 KiB is refused.
#[test]
fn lds_past_the_groups_32_kib_is_refused() {
    let mut native = super::lds_loop_tests::tile(false);
    native.io = crate::native::StageIo::Cs(crate::native::ComputeIo {
        threads: [64, 1, 1],
        rsrc2: (66 << 15) | 1 << 1, // 66 * 512 bytes
    });
    let (_, did) = emitted(&native, NAMED);
    assert_eq!(
        did,
        Some(Err("the paired form past the group's 32 KiB of shared memory"))
    );
}

/// Every program the switch does not name comes out byte for byte as with the switch unset:
/// another program named, or this one on a host of 64-lane waves (no paired form there).
#[test]
fn a_program_not_named_is_translated_as_before() {
    for (label, native) in fixtures() {
        let (plain, did) = emitted(&native, None);
        assert_eq!(did, None, "{label}");
        let (other, did) = emitted(&native, OTHER);
        assert_eq!(did, None, "{label}: the paired form is not asked for another program");
        assert_eq!(other, plain, "{label}");
        let (wide_plain, _) = emitted_on(&native, None, 64);
        let (wide_named, did) = emitted_on(&native, NAMED, 64);
        assert_eq!(did, None, "{label}: no paired form on a host of 64-lane waves");
        assert_eq!(wide_named, wide_plain, "{label}");
    }
}

/// The paired form's translation does not depend on anything a translation before it on
/// the thread left behind: the same program twice, and around another program.
#[test]
fn the_paired_form_translates_alike_every_time() {
    let first = emitted(&super::lds_loop_tests::tile(true), NAMED).0.expect("paired");
    let _ = emitted(&super::lds_loop_tests::tile(false), NAMED);
    let _ = emitted(&unsupported_lds(), None);
    let again = emitted(&super::lds_loop_tests::tile(true), NAMED).0.expect("paired");
    assert_eq!(first, again);
}

/// `LVINUX_KNOWN_SHADERS`'s three raster-classification compute programs of the sun's direct
/// light (`eae3498e6553afa8`, `67353810417f6c19`, `4e9b58cc637d9272`; larp-amd `e27b679`,
/// iceboerg00/larp-amd#177). Upstream adds a by-hash lane-pair rule for them because every
/// other form there refuses them at 32 lanes and the dispatch is dropped every frame; this
/// tree's form chain already lowers all three at 32 lanes (two folded, two console lanes a
/// host lane, one wave-wide with the halves meeting on their own), so no rule is added here
/// and this pins that they stay lowered on a 32-lane host. The containers are the title's
/// and stay outside the tree: `LVINUX_KNOWN_SHADERS` names a local `known-shaders.bin` (the
/// record `LVINUX_PIPELINE_BOOK=1` writes: a 37-byte header of stage, BLAKE3 and length,
/// then the container).
#[test]
#[ignore = "reads a local shader cache of the title (LVINUX_KNOWN_SHADERS)"]
fn the_three_raster_classification_programs_lower_at_32_lanes() {
    const PROGRAMS: [&str; 3] = [
        "eae3498e6553afa8",
        "67353810417f6c19",
        "4e9b58cc637d9272",
    ];
    let path = std::env::var_os("LVINUX_KNOWN_SHADERS")
        .expect("LVINUX_KNOWN_SHADERS (the ignored cache test reads it)");
    let bytes = std::fs::read(&path).expect("the shader cache");
    let mut seen = 0;
    let mut pos = 0;
    while pos + 37 <= bytes.len() {
        let hash = &bytes[pos + 1..pos + 9];
        let len = u32::from_le_bytes(bytes[pos + 33..pos + 37].try_into().expect("4")) as usize;
        pos += 37;
        let Some(container) = bytes.get(pos..pos + len) else { break };
        pos += len;
        let short: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        if !PROGRAMS.contains(&short.as_str()) {
            continue;
        }
        seen += 1;
        let host = lower::TEST_HOST_WAVE.replace(Some(32));
        super::TEST_PAIRED.set(None);
        super::TEST_WAVE_SIZE.set(None);
        let r = lower::with_program(&short, || super::translate(container));
        let did = super::TEST_PAIRED.take();
        let wave = super::TEST_WAVE_SIZE.take();
        lower::TEST_HOST_WAVE.set(host);
        assert_eq!(did, None, "{short}: no by-hash rule, the form chain takes it");
        let shader = r.unwrap_or_else(|e| panic!("{short}: refused at 32 lanes: {e}"));
        assert_eq!(shader.stage, HwStage::Cs, "{short}");
        assert_eq!(wave, Some(Some(32)), "{short}: a 32-lane translation");
    }
    assert_eq!(seen, 3, "all three programs in the local shader cache");
}
