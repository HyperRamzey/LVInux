//! DLSS Ray Reconstruction's own work (`LVINUX_RR=1`, [`crate::streamline`]):
//! the title's G-buffer watched for the guides ray reconstruction takes
//! ([`gbuffer`]) and their decode from the title's encodings into the linear
//! textures it reads ([`decode`]).
//!
//! Ray reconstruction replaces DLSS Super Resolution at the same
//! `FidelityFX` upscaling hook, one evaluation per dispatch. Neither part is
//! on by default: [`gbuffer::watch`] is called when the upscaler is made with
//! ray reconstruction, and the pass in [`decode`] is made on a thread when it
//! is likely to be needed. A run without it (every run without `LVINUX_RR=1`)
//! does neither.

pub(crate) mod decode;
pub mod gbuffer;
