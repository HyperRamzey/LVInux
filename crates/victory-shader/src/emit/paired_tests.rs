//! The paired form on a card: a console wave64 compute program named for it
//! (`VICTORY_PAIRED_FOR`, [`super::paired_lower_tests`]'s test list) is translated with waves
//! of 32 and run, and its output is what the console's 64-lane wave computes — here the tile of
//! `lds_loop_tests`, whose lanes read the shared memory the opposite half wrote. The other
//! tests are its translation (`paired_lower_tests`); this one is the pixels.
//!
//! Re-authored for this tree from the mechanism of the fork's `paired_tests` (ProjectLeonida/
//! mandy `8d300d783`): the expected values are the console's, worked out in code.

use super::host::{Dispatch, Host, Root, View};
use super::paired_lower_tests::{NAMED, emitted};

/// `lds_loop_tests`' 8 × 8 tile, in the paired form, against the console's wave.
#[cfg(windows)]
#[test]
#[ignore = "requires a wave32-capable D3D12 device (SM 6.6)"]
fn tile_pixels_match_the_console_wave_in_the_paired_form() {
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let host = Host::new(false).expect("SM 6.6 D3D12 device");
    for shared_light in [false, true] {
        let native = super::lds_loop_tests::tile(shared_light);
        let (shader, did) = emitted(&native, NAMED);
        // (a silent skip — the form not asked for, or refused — must fail here)
        assert_eq!(
            did,
            Some(Ok((Some(32), if shared_light { 2 } else { 0 }))),
            "the paired form, waves of 32, shared light {shared_light}"
        );
        let shader = shader.expect("the paired form's translation");
        let (root, pipeline) = host.compute_pipeline(&shader).expect("compute pipeline");
        let out = host
            .dispatch(
                &root,
                &pipeline,
                &Dispatch {
                    roots: vec![(
                        0,
                        Root::Constants(vec![0; shader.user_data_dwords().max(1) as usize]),
                    )],
                    views: &[View::TextureUav(8, 8)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .expect("dispatch and copy the texture back");

        // The console's wave of 64: the lanes of a round store, then all read the lane of
        // the opposite half; four rounds in all. (The tile writes, waits and reads as one
        // wave; the host's lane 0..31 and 32..63 are the console's, two console lanes a
        // thread.)
        let mut intensity: [u32; 64] = std::array::from_fn(|t| t as u32);
        let mut lds = [0; 64];
        let rounds = if shared_light { 4 } else { 0 };
        for round in 0..rounds {
            let first = 16 * round;
            lds[first..].copy_from_slice(&intensity[first..]);
            for t in first..64 {
                intensity[t] += lds[t ^ 63];
            }
        }
        assert_eq!(out[0].len(), 64 * 4);
        for (t, rgba) in out[0].chunks_exact(4).enumerate() {
            let expected = [intensity[t] as f32 / 512.0, 0.5, 0.0, 1.0];
            assert_eq!(
                rgba,
                expected.map(f32::to_bits),
                "pixel {t}, shared light {shared_light}, in the paired form"
            );
        }
        eprintln!("64 RGBA32F pixels matched in the paired form (shared light {shared_light})");
    }
}
