//! SDK-free regressions from independently verified synthetic BC blocks.
//! See docs/bcpack.md for provenance and the importer command.

use super::*;

struct Case {
    name: &'static str,
    packed: &'static str,
    size: usize,
    hash: u64,
}

fn hex(label: &str, text: &str) -> Vec<u8> {
    assert!(
        text.len().is_multiple_of(2),
        "{label}: odd hex length {}",
        text.len()
    );
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digits = std::str::from_utf8(pair)
                .unwrap_or_else(|_| panic!("{label}: non-UTF-8 hex digits"));
            u8::from_str_radix(digits, 16).unwrap_or_else(|e| panic!("{label}: {e}"))
        })
        .collect()
}

#[test]
#[should_panic(expected = "case: odd hex length 3")]
fn hex_rejects_an_odd_length() {
    let _ = hex("case", "abc");
}

#[test]
#[should_panic(expected = "case: invalid digit found in string")]
fn hex_rejects_a_non_hex_digit() {
    let _ = hex("case", "zz");
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// Golden cases whose expected bytes were produced through the pre-fix
/// ascending BC6H mode 13/14 base-bit order. They are listed rather than
/// regenerated: the fixture that produced them (Mandy #2567) is unavailable,
/// so a corrected expectation cannot be derived independently. The production
/// layout follows DirectXTex `ms_aDesc` and bcdec instead; see the
/// `bc6_modes_13_and_14_pack_high_base_bits_most_significant_first` check.
/// Each listed case must still differ from its pinned hash, so the list cannot
/// silently go stale in the other direction.
const STALE_BC6_BASE_ORDER: &[&str] = &[
    "bc6-mode13-partition0",
    "bc6-mode13-partition1",
    "bc6-mode13-partition2",
    "bc6-mode13-partition3",
    "bc6-mode13-partition4",
    "bc6-mode13-partition5",
    "bc6-mode13-partition6",
    "bc6-mode13-partition7",
    "bc6-mode13-partition8",
    "bc6-mode13-partition9",
    "bc6-mode13-partition10",
    "bc6-mode13-partition11",
    "bc6-mode13-partition12",
    "bc6-mode13-partition13",
    "bc6-mode13-partition14",
    "bc6-mode13-partition15",
    "bc6-mode13-partition17",
    "bc6-mode13-partition18",
    "bc6-mode13-partition19",
    "bc6-mode13-partition20",
    "bc6-mode13-partition21",
    "bc6-mode13-partition23",
    "bc6-mode13-partition24",
    "bc6-mode13-partition25",
    "bc6-mode13-partition26",
    "bc6-mode13-partition27",
    "bc6-mode13-partition28",
    "bc6-mode13-partition29",
    "bc6-mode13-partition31",
    "bc6-mode14-partition0",
    "bc6-mode14-partition1",
    "bc6-mode14-partition2",
    "bc6-mode14-partition3",
    "bc6-mode14-partition4",
    "bc6-mode14-partition5",
    "bc6-mode14-partition6",
    "bc6-mode14-partition7",
    "bc6-mode14-partition8",
    "bc6-mode14-partition9",
    "bc6-mode14-partition10",
    "bc6-mode14-partition11",
    "bc6-mode14-partition12",
    "bc6-mode14-partition13",
    "bc6-mode14-partition14",
    "bc6-mode14-partition15",
    "bc6-mode14-partition16",
    "bc6-mode14-partition17",
    "bc6-mode14-partition18",
    "bc6-mode14-partition19",
    "bc6-mode14-partition20",
    "bc6-mode14-partition21",
    "bc6-mode14-partition22",
    "bc6-mode14-partition23",
    "bc6-mode14-partition24",
    "bc6-mode14-partition25",
    "bc6-mode14-partition26",
    "bc6-mode14-partition27",
    "bc6-mode14-partition28",
    "bc6-mode14-partition29",
    "bc6-mode14-partition30",
    "bc6-mode14-partition31",
    "bc6-random-17",
    "bc6-random-255",
    "bc6-random-256",
    "bc6-random-257",
    "bc6-random-1024",
];

#[test]
fn independent_synthetic_goldens() {
    let tables = Tables::builtin().unwrap();
    let groups: [&[Case]; 7] = [
        include!("bcpack_goldens/bc1.rs"),
        include!("bcpack_goldens/bc2.rs"),
        include!("bcpack_goldens/bc3.rs"),
        include!("bcpack_goldens/bc4.rs"),
        include!("bcpack_goldens/bc5.rs"),
        include!("bcpack_goldens/bc6.rs"),
        include!("bcpack_goldens/bc7.rs"),
    ];
    let mut count = 0;
    let mut stale = 0;
    for (bc, cases) in (1..=7).zip(groups) {
        for case in cases {
            let packed = hex(case.name, case.packed);
            let mut guarded = vec![0xa5; case.size + 32];
            let output = &mut guarded[16..16 + case.size];
            decode(bc, &packed, output, &tables).expect(case.name);
            let digest = fnv(output);
            count += 1;
            assert!(guarded[..16].iter().chain(&guarded[16 + case.size..]).all(|&b| b == 0xa5));
            if STALE_BC6_BASE_ORDER.contains(&case.name) {
                stale += 1;
                assert_ne!(
                    digest,
                    case.hash,
                    "{} now matches its stale golden: the decoder has regressed to the old \
                     ascending BC6H mode 13/14 base-bit order, which must not be re-blessed. \
                     See `bc6_modes_13_and_14_pack_high_base_bits_most_significant_first` \
                     (crates/lvinux-formats/src/bcpack.rs:3870) for the corrected order.",
                    case.name
                );
                continue;
            }
            assert_eq!(digest, case.hash, "{}", case.name);
            if case.name.ends_with("-request") {
                for cut in [0, 1, packed.len() / 2] {
                    assert!(decode(bc, &packed[..cut], &mut guarded[16..16 + case.size], &tables).is_err(),
                            "{} truncated at {cut}", case.name);
                }
                let mut padded = packed.clone();
                padded.extend([0; 8]);
                decode(bc, &padded, &mut guarded[16..16 + case.size], &tables).unwrap();
                assert_eq!(fnv(&guarded[16..16 + case.size]), case.hash);
                padded.push(0xff);
                assert!(decode(bc, &padded, &mut guarded[16..16 + case.size], &tables).is_err());
            }
        }
    }
    // One case per (endpoint, index) pair: the duplicates the generator emitted
    // twice are gone.
    assert_eq!(count, 1062);
    assert_eq!(stale, STALE_BC6_BASE_ORDER.len());
}

/// The AVX2 fused lane rounds and the scalar lanes decode the whole golden
/// corpus identically: same outcome and same bytes on every case, whole and
/// cut in half. The AVX2 loop must actually have run; a machine without AVX2
/// says why it skipped, so a silent pass cannot stand in for a comparison.
#[test]
fn avx2_and_scalar_agree_on_the_whole_corpus() {
    #[cfg(not(target_arch = "x86_64"))]
    {
        eprintln!("skipping: not an x86-64 build, so there is no AVX2 path to compare");
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if !std::is_x86_feature_detected!("avx2") {
            eprintln!("skipping: this CPU does not report AVX2, so there is no AVX2 path to compare");
            return;
        }
        let tables = Tables::builtin().unwrap();
        let groups: [&[Case]; 7] = [
            include!("bcpack_goldens/bc1.rs"),
            include!("bcpack_goldens/bc2.rs"),
            include!("bcpack_goldens/bc3.rs"),
            include!("bcpack_goldens/bc4.rs"),
            include!("bcpack_goldens/bc5.rs"),
            include!("bcpack_goldens/bc6.rs"),
            include!("bcpack_goldens/bc7.rs"),
        ];
        let (mut decodes, mut rounds) = (0, 0);
        for (bc, cases) in (1..=7u8).zip(groups) {
            for case in cases {
                let packed = hex(case.name, case.packed);
                for input in [&packed[..], &packed[..packed.len() / 2]] {
                    let mut scalar = vec![0u8; case.size];
                    let mut vector = vec![0u8; case.size];
                    let before = avx2::fused_rounds_run();
                    let rs = decode_with(bc, input, &mut scalar, &tables, false);
                    let rv = decode_with(bc, input, &mut vector, &tables, true);
                    rounds += avx2::fused_rounds_run() - before;
                    assert_eq!(
                        rs.is_ok(),
                        rv.is_ok(),
                        "{}: scalar and AVX2 disagree on the outcome",
                        case.name
                    );
                    // A failed decode's partially written destination is not
                    // part of the contract; every whole golden stream is valid.
                    if rs.is_ok() {
                        assert_eq!(scalar, vector, "{}: decoded bytes", case.name);
                    }
                    decodes += 1;
                }
            }
        }
        eprintln!("AVX2 and scalar agree on {decodes} decodes; {rounds} AVX2 fused rounds");
        assert_eq!(decodes, 2 * 1062, "the corpus size");
        assert!(rounds > 0, "the AVX2 fused lane loop never ran");
    }
}
