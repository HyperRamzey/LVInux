//! Presented planes as one image: the console's display shows each plane's
//! source rectangle scaled into its place on the screen, and puts the
//! second (the interface) over the first (the scene). The game presents two
//! planes on Series S; a title with a dynamic resolution presents part of
//! its texture (`D3D12XBOX_PRESENT_PLANE_PARAMETERS::pSrcViewRects`).
//!
//! An HDR10 (PQ / BT.2020) present composes differently: the scene is
//! decoded from PQ, the second plane is the SDR interface (gamma 2.2,
//! BT.709, premultiplied) lifted to the interface's paper white and taken
//! to BT.2020, the two are blended in linear light and the result is
//! re-encoded to PQ (`ps_pq`, Darner `compose.rs:126-131`). The interface
//! is the SDR plane: the queue promotes the HDR10 plane to the base even
//! when it was presented second (`queue.rs`, `plane_order`). No upstream
//! fork branches on the second plane's own colour-space word, so a second
//! plane tagged HDR10 is treated as that SDR interface too (Darner
//! `compose.rs:216-224`, Retterry `compose.rs:80-87`, LARP
//! `planes.rs:62-74`). With no HDR10
//! present the two colour-space constants stay zero and `ps` runs exactly
//! as it did before HDR existed — unless the base plane is tagged HDR10
//! and the chain refused it: the run stays SDR, so `ps` decodes the PQ
//! scene to BT.709 at BT.2408's 203-nit graphics white (mode 2,
//! [`output_constants`]) rather than showing PQ codes as gamma 2.2.
//!
//! scRGB (FP16, word 1) is linear light at 80 nits per unit, so an SDR
//! interface over it needs its own compose mode: mode 3 decodes the
//! interface with the same gamma 2.2, expresses it in scRGB's units at the
//! interface's paper white and blends in linear light without saturating
//! the scene's highlights (`LVINUX_COMPOSE_SCRGB`, on unless `0`). Before
//! that mode, `ps` took the straight coded blend: the interface sat at 80
//! nits and the scene was clamped to 1.0 (`docs/hdr.md`'s scRGB row).
//!
//! It also holds the live exposure pass (fidelity plan F3): an EV offset
//! over the upscaled scene, recorded into the title's list right after DLSS
//! produced that scene and before the title's interface composite. The
//! transfer functions are the standard sRGB and PQ curves (public); the
//! pass follows `crates/larp-gpu/src/planes.rs` of larp (GPL-3.0-or-later,
//! `bb5ca5b`) in structure, at `LVINUX_EXPOSURE` in place of its
//! `LARP_EXPOSURE`.

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::host::Host;

/// Logs its message the first time its call site runs (as `streamline.rs`).
macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// Display-space lift of dark scene pixels, before the interface is blended.
/// Zero preserves the title's output; the largest accepted lift is 0.3.
pub(crate) fn shadow_lift() -> f32 {
    std::env::var("LVINUX_SHADOW_LIFT")
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 0.3)
}

/// Live exposure offset in EV (`LVINUX_EXPOSURE`): read at each call, so the
/// F1 menu's generic live write takes effect on the next frame. 0 = off; the
/// largest accepted offset is ±2 EV, and a non-finite value is off.
pub(crate) fn exposure_ev() -> f32 {
    std::env::var("LVINUX_EXPOSURE")
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(-2.0, 2.0)
}

/// Whether [`exposure_ev`] asks for the pass at all. The smallest offset the
/// menu offers is 0.25 EV, far above the dead band; values inside it are
/// float noise from a launcher and mean off.
pub(crate) fn exposure_on() -> bool {
    exposure_ev().abs() > 1e-4
}

/// Where a plane is shown: its source rectangle (pixels of its texture,
/// left, top, right, bottom; `None`: all of it) and its place on the screen
/// (fractions of it, the same order; `None`: all of it), as
/// `pSrcViewRects` and `pDestPlacementBase` give them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Placement {
    pub source: Option<[i32; 4]>,
    pub dest: Option<[f32; 4]>,
}

impl Placement {
    pub const WHOLE: Placement = Placement { source: None, dest: None };

    /// The texture shown whole over the whole screen.
    pub(crate) fn is_whole(&self, width: u64, height: u32) -> bool {
        self.uv(width, height) == [0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0]
    }

    /// The shader's constants: the source as texture coordinates, then the
    /// place on the screen.
    pub(crate) fn uv(&self, width: u64, height: u32) -> [f32; 8] {
        let [w, h] = [width as f32, height as f32];
        let source = self.source.map_or([0.0, 0.0, 1.0, 1.0], |[l, t, r, b]| {
            [l as f32 / w, t as f32 / h, r as f32 / w, b as f32 / h]
        });
        let dest = self.dest.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        [source[0], source[1], source[2], source[3], dest[0], dest[1], dest[2], dest[3]]
    }
}

/// Root constants: each plane's source and place (8 each), whether there
/// is a second plane, the shadow lift, the output mode ([`output_constants`]),
/// then the paper white the mode needs in nits.
const CONSTANTS: u32 = 20;

// SMPTE ST 2084's constants, written as the standard writes them; the shader
// below carries the same numbers.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

/// BT.2408's graphics white in nits: what a PQ frame is decoded to when the
/// display stays SDR — the screenshot's tone map and the composer's
/// refused-chain mode ([`output_constants`]' mode 2) share it.
pub(crate) const SDR_WHITE_NITS: f32 = 203.0;

/// Linear BT.709 to linear BT.2020, rows applied to a column (r, g, b); the
/// compose shader carries the same seven digits (Darner `host/hdr.rs:60-64`).
#[allow(dead_code)] // the tests' oracle; the shader has its own copy
pub(crate) const P709_TO_P2020: [[f64; 3]; 3] = [
    [0.6274039, 0.3292830, 0.0433131],
    [0.0690973, 0.9195404, 0.0113623],
    [0.0163914, 0.0880133, 0.8955953],
];

/// Linear BT.2020 to linear BT.709, the inverse of [`P709_TO_P2020`] as the
/// standard's rounded digits give it (row sums 1.0001, 1.0, 0.9999; the
/// product with `P709_TO_P2020` is the identity within 5e-5). The mode 2
/// PQ decode uses it, and the shader carries the same digits.
pub(crate) const P2020_TO_P709: [[f64; 3]; 3] = [
    [1.6605, -0.5876, -0.0728],
    [-0.1246, 1.1329, -0.0083],
    [-0.0182, -0.1006, 1.1187],
];

/// SMPTE ST 2084 inverse EOTF: linear light as a fraction of 10000 nits to
/// the 0 to 1 PQ signal. Non-finite and out-of-range values are clamped.
pub(crate) fn linear_to_pq(linear: f64) -> f64 {
    let y = if linear.is_finite() { linear.clamp(0.0, 1.0) } else { 0.0 };
    let p = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p)).powf(PQ_M2)
}

/// The SDR interface's decode, one rule for every consumer: the console's
/// interface is gamma-2.2-coded BT.709 (the composer's `ps_pq` and mode 3
/// lift it with `pow(colour, 2.2)`), so the glyph words in `host/font.rs`
/// decode with this and a menu grey lands on the same light as the title's
/// own HUD grey at the same 8-bit code.
pub(crate) fn interface_linear(value: f64) -> f64 {
    if value.is_finite() { value.clamp(0.0, 1.0).powf(2.2) } else { 0.0 }
}

/// SMPTE ST 2084 EOTF: the 0 to 1 PQ signal to linear light as a fraction
/// of 10000 nits. Non-finite and out-of-range values are clamped.
pub(crate) fn pq_to_linear(pq: f64) -> f64 {
    let n = if pq.is_finite() { pq.clamp(0.0, 1.0) } else { 0.0 };
    let p = n.powf(1.0 / PQ_M2);
    ((p - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * p)).powf(1.0 / PQ_M1)
}

/// Whether a plane carries the HDR10 colour space: the tag the present path
/// asks the chain to take ([`crate::queue::COLOR_SPACE_HDR10`], the scene's
/// own colour space, PQ-encoded BT.2020).
fn plane_is_hdr10(space: Option<u32>) -> bool {
    space == Some(crate::queue::COLOR_SPACE_HDR10)
}

/// Whether a plane carries scRGB's word ([`crate::queue::COLOR_SPACE_SCRGB`],
/// 1): linear light at 80 nits per unit on an FP16 chain.
fn plane_is_scrgb(space: Option<u32>) -> bool {
    space == Some(crate::queue::COLOR_SPACE_SCRGB)
}

/// The output colour space's two root constants: the compose mode and, when
/// the mode needs one, the interface's paper white in nits.
///
/// [18] is the mode: 0 leaves the composer's output byte-identical to
/// before HDR existed (the SDR path); 1 composes in PQ (an HDR10 chain, so
/// `paper` is `Some`); 2 is a PQ-tagged plane on a chain that refused
/// HDR10, so the run stays SDR and the scene is decoded and taken to
/// BT.709 at BT.2408's [`SDR_WHITE_NITS`] rather than shown as gamma-2.2
/// codes; 3 is an scRGB (FP16, word 1) chain, whose values are linear
/// light at 80 nits per unit, so the SDR interface is decoded at its paper
/// white and expressed in those units ([`crate::host::hdr::paper_white`],
/// passed as `sc_paper`).
///
/// `paper` is [`crate::host::hdr_paper`]: `Some` exactly when this
/// present's swap chain is R10G10B10A2 with the PQ colour space, and then
/// the chain's own answer wins whatever the plane's tag says (the mode 1
/// interface lift is what an SDR plane over a PQ output needs). `sc_chain`
/// is the base plane's word 1 with the switch on ([`scrgb_compose`]); an
/// HDR10 chain and an scRGB chain cannot both be true — the chain is made
/// from the base plane's format, and format 10 pairs with word 1 while 24
/// pairs with 12 ([`crate::queue::swap_chain_color_space`]) — so the order
/// below only documents which constant a contradictory call would keep.
fn output_constants(
    paper: Option<f32>,
    plane_hdr10: bool,
    sc_chain: bool,
    sc_paper: f32,
) -> [u32; 2] {
    match paper {
        Some(paper) => [1, paper.to_bits()],
        None if sc_chain => [3, sc_paper.to_bits()],
        None if plane_hdr10 => [2, SDR_WHITE_NITS.to_bits()],
        None => [0, 0],
    }
}

/// How the last composed frame's values reach the back buffer, as the
/// screenshot's Float16 conversion needs it ([`crate::screenshot`]): nothing
/// composed this present (the pre-existing scRGB curve), scRGB's linear
/// light (colour space 1), or gamma-coded 0..1 values (the SDR path and
/// mode 2's refused-chain decode).
pub(crate) const FRAME_NONE: u32 = 0;
pub(crate) const FRAME_LINEAR: u32 = 1;
pub(crate) const FRAME_CODED: u32 = 2;

static COMPOSED_SPACE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(FRAME_NONE);

/// [`COMPOSED_SPACE`] as the last composed frame left it.
pub(crate) fn composed_space() -> u32 {
    COMPOSED_SPACE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Forgets the composed frame's space: the present being started has not
/// composed yet ([`crate::screenshot::take`], once a present), so a frame
/// read back without the composer (a whole-plane copy) keeps the curve.
pub(crate) fn forget_composed_space() {
    COMPOSED_SPACE.store(FRAME_NONE, std::sync::atomic::Ordering::Relaxed)
}

/// [`composed_space`]'s value for a frame [`Composer::record`] is about to
/// draw: scRGB's word is linear light (1.0 = 80 nits); every other word —
/// SDR, the refused HDR10 decode, or none — is drawn as gamma-coded values.
fn composed_space_of(space: Option<u32>) -> u32 {
    if space == Some(crate::queue::COLOR_SPACE_SCRGB) {
        FRAME_LINEAR
    } else {
        FRAME_CODED
    }
}

pub(crate) const SOURCE: &str = r#"
Texture2D<float4> scene : register(t0);
Texture2D<float4> over : register(t1);
SamplerState smooth_ : register(s0);
cbuffer Planes : register(b0) {
    float4 scene_source; float4 scene_place;
    float4 over_source; float4 over_place;
    uint has_over; float shadow_lift;
    uint mode; float paper_white;
};
struct V { float4 at : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    V v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.at = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}
// A plane at screen position `uv`: its source rectangle stretched over its
// place, nothing (zero) outside that place.
float4 plane(Texture2D<float4> t, float4 source, float4 place, float2 uv) {
    float2 f = (uv - place.xy) / (place.zw - place.xy);
    if (any(f < 0) || any(f > 1)) return 0;
    float2 sample_uv = lerp(source.xy, source.zw, f);
    if (any(source.xy != 0) || any(source.zw != 1)) {
        // The sampler clamps at the texture edge. When a crop is enlarged,
        // clamp at its outer texel centres so the filter stays inside it.
        uint width, height;
        t.GetDimensions(width, height);
        float2 half_texel = 0.5 / float2(width, height);
        sample_uv = clamp(sample_uv, source.xy + half_texel, source.zw - half_texel);
    }
    return t.SampleLevel(smooth_, sample_uv, 0);
}
// Bit-level NaN/Inf-safe saturate (from aki-gta6/aki-runtime 33c21b9 via ProjectLeonida/mandy a8d2f48):
// plain saturate(NaN) evaluates to 0.0 (black specks / black sun).
float clean1(float x) {
#if CLEAN
    return (asuint(x) & 0x7FFFFFFFu) > 0x7F800000u ? 1.0 : saturate(x);
#else
    return saturate(x);
#endif
}
float3 clean(float3 x) {
    return float3(clean1(x.r), clean1(x.g), clean1(x.b));
}
// A linear chain's scene channels: non-finite becomes 1.0 (the white
// clean1 picks), but values are NOT saturated -- scRGB light above 1.0 is
// a highlight the chain can show, and mode 3 must keep it.
float nan1(float x) {
#if CLEAN
    return (asuint(x) & 0x7FFFFFFFu) > 0x7F800000u ? 1.0 : x;
#else
    return x;
#endif
}
float3 nan3(float3 x) {
    return float3(nan1(x.r), nan1(x.g), nan1(x.b));
}
// SMPTE ST 2084 (PQ): a signal and linear light as a fraction of 10000 nits.
static const float PQ_M1 = 0.1593017578125, PQ_M2 = 78.84375;
static const float PQ_C1 = 0.8359375, PQ_C2 = 18.8515625, PQ_C3 = 18.6875;
float3 pq_to_linear(float3 n) {
    float3 p = pow(saturate(n), 1.0 / PQ_M2);
    return pow(max(p - PQ_C1, 0) / (PQ_C2 - PQ_C3 * p), 1.0 / PQ_M1);
}
float3 linear_to_pq(float3 l) {
    float3 p = pow(saturate(l), PQ_M1);
    return pow((PQ_C1 + PQ_C2 * p) / (1 + PQ_C3 * p), PQ_M2);
}
static const float3x3 BT709_TO_BT2020 = {
    0.6274039, 0.3292830, 0.0433131,
    0.0690973, 0.9195404, 0.0113623,
    0.0163914, 0.0880133, 0.8955953,
};
static const float3x3 BT2020_TO_BT709 = {
    1.6605, -0.5876, -0.0728,
    -0.1246, 1.1329, -0.0083,
    -0.0182, -0.1006, 1.1187,
};
// A PQ-tagged scene (HDR10, BT.2020) on a chain that refused HDR10: the
// display stays SDR, so decode PQ to linear light, take it to BT.709 at
// BT.2408's 203-nit graphics white, and encode gamma 2.2 — the same
// interface encoding the SDR path below blends the overlay in.
float3 pq_to_sdr(float3 n) {
    float3 l = mul(BT2020_TO_BT709, pq_to_linear(clean(n))) * (10000.0 / paper_white);
    return pow(saturate(max(l, 0.0)), 1.0 / 2.2);
}
// An HDR10 scene with the SDR interface (gamma 2.2, BT.709, premultiplied)
// over it at paper white, blended in linear light and re-encoded as PQ.
float4 ps_pq(float4 s, float4 o) {
    // The same display-space lift the SDR path applies to its coded scene:
    // PQ codes are display-referred too, so the statement lands here and
    // before the decode. Without it LVINUX_SHADOW_LIFT did nothing on every
    // HDR10 present while the F1 slider promised it live.
    float3 coded = clean(s.rgb);
    float dark = saturate(1.0 - 2.0 * max(coded.r, max(coded.g, coded.b)));
    coded += shadow_lift * dark * dark;
    float a = clean1(o.a);
    float3 colour = a > 0 ? saturate(o.rgb / a) : 0;
    float3 ui = mul(BT709_TO_BT2020, pow(colour, 2.2)) * (paper_white / 10000.0);
    float3 l = ui * a + pq_to_linear(coded) * (1 - a);
    return float4(clean(linear_to_pq(l)), 1);
}
float4 ps(V v) : SV_Target {
    float4 s = plane(scene, scene_source, scene_place, v.uv);
    // Both the PQ path (mode 1) and the scRGB path (mode 3) below read the
    // overlay: sample it once here, before either branch. Declared inside a
    // branch it was invisible to the other, and HLSL compiles the whole unit,
    // so every entry failed with `use of undeclared identifier 'o'`.
    float4 o = has_over != 0 ? plane(over, over_source, over_place, v.uv) : 0;
    if (mode == 1) {
        return ps_pq(s, o);
    }
    if (mode == 3) {
        // An SDR interface over a linear scRGB scene: decode the interface
        // at its paper white, express it in scRGB's units (1.0 = 80 nits),
        // blend in linear light, and never saturate the scene's highlights.
        // The shadow lift is the SDR path's statement, applied to gamma-2.2
        // code and re-encoded; `dark` weights it away by code 0.5. A raw
        // linear add would be 0.12 * 80 = 9.6 nits, five times the 1.9 nits
        // the same 0.12 code lift means on the 203-nit SDR paper white.
        float3 c = pow(max(nan3(s.rgb), 0.0), 1.0 / 2.2);
        float dark = saturate(1.0 - 2.0 * max(c.r, max(c.g, c.b)));
        float3 delta = shadow_lift * dark * dark;
        s.rgb += pow(c + delta, 2.2) - pow(c, 2.2);
        float a = clean1(o.a);
        float3 colour = a > 0 ? saturate(o.rgb / a) : 0;
        float3 ui = pow(colour, 2.2) * (paper_white / 80.0);
        float3 l = ui * a + nan3(s.rgb) * (1 - a);
        return float4(l, 1);
    }
    if (mode == 2) {
        // A PQ scene on a chain that refused HDR10: decode it for SDR.
        s.rgb = pq_to_sdr(s.rgb);
    }
    // Preserve bright and saturated highlights. The overlay is blended only
    // afterwards, so opaque phone/interface pixels retain their own colour.
    float dark = saturate(1.0 - 2.0 * max(s.r, max(s.g, s.b)));
    s.rgb += shadow_lift * dark * dark;
    return float4(clean(o.rgb + s.rgb * (1 - clean1(o.a))), 1);
}
// One plane alone, unclamped: what a copy into a swap chain of its family
// would show (a float swap chain keeps values above one).
float4 ps_single(V v) : SV_Target {
    return float4(scene.SampleLevel(smooth_, v.uv, 0).rgb, 1);
}
"#;

/// Whether the composer's clamp keeps a NaN from coming out black
/// (`LVINUX_COMPOSE_NAN=0`: plain `saturate`, as before).
fn clean() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_COMPOSE_NAN").is_none_or(|v| v != "0"))
}

/// Whether an scRGB (FP16, word 1) chain composes its SDR interface in
/// linear light (`LVINUX_COMPOSE_SCRGB`, on unless `0`): mode 3 of
/// [`output_constants`] and the glyph white in `host/font.rs`. Off restores
/// the pre-fix straight blend, which read the interface at 80 nits.
fn scrgb_compose() -> bool {
    crate::toggled!("LVINUX_COMPOSE_SCRGB")
}

pub(crate) struct Composer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    views: Vec<ID3D12DescriptorHeap>,
    step: u32,
    format: DXGI_FORMAT,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Composer {}
// SAFETY: as above.
unsafe impl Sync for Composer {}

fn compile(entry: &str, target: &str) -> windows::core::Result<Vec<u8>> {
    let source = format!("#define CLEAN {}\n{SOURCE}", u8::from(clean()));
    // The system's compiler, then DXC (`crate::hlsl::compile_for`). The root
    // signature is made below, not declared in the source: Wine's compiler
    // accepts a `[RootSignature]` and leaves it out of the code, and DXC is
    // not there to compile it instead.
    crate::hlsl::compile_for("compose", &source, entry, target)
}

/// Logs a failed step of making the composer, with its HRESULT, and passes
/// the error on (the caller logs it again as "not made").
fn step<T>(what: &str, r: windows::core::Result<T>) -> windows::core::Result<T> {
    if let Err(e) = &r {
        tracing::warn!(step = what, hresult = format_args!("{:#010x}", e.code().0), error = %e, "composer step failed");
    }
    r
}

/// The composer's root signature, as the source's `RS` string once said it:
/// both planes as one descriptor table at `t0` for the pixel stage, the 20
/// plane constants at `b0` for the pixel stage, and one linear clamping
/// sampler at `s0`. Made here and not taken from the shader: Wine's compiler
/// leaves a `[RootSignature]` out of the code. `ps_single` reads the first
/// view alone and ignores the rest, so one signature serves both pipelines.
fn with_signature_description<T>(f: impl FnOnce(&D3D12_VERSIONED_ROOT_SIGNATURE_DESC) -> T) -> T {
    let range = root_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 2, 0);
    let params = [
        root_table(&range, D3D12_SHADER_VISIBILITY_PIXEL),
        D3D12_ROOT_PARAMETER1 {
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..root_constants(0, CONSTANTS)
        },
    ];
    let samplers = [D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        MipLODBias: 0.0,
        MaxAnisotropy: 16,
        ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
        BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    f(&desc)
}

/// [`with_signature_description`], serialized and made on `device`. Its
/// static samplers go through the list first
/// ([`crate::pipeline::samplers::know_own`]), so they take their places like
/// the title's in every run.
fn root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    with_signature_description(|desc| {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        // SAFETY: the description points at the live range, parameters and
        // sampler; the blobs are read in full before they are released.
        unsafe {
            if let Err(e) = D3D12SerializeVersionedRootSignature(desc, &mut blob, Some(&mut error)) {
                if let Some(error) = error {
                    let text = std::slice::from_raw_parts(
                        error.GetBufferPointer().cast::<u8>(),
                        error.GetBufferSize(),
                    );
                    tracing::warn!("composer root signature: {}", String::from_utf8_lossy(text).trim_end_matches('\0'));
                }
                return Err(e);
            }
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes =
                std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            crate::pipeline::samplers::know_own(device, bytes);
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            Ok(root)
        }
    })
}

/// A range of `count` descriptors of `kind` from `register` in `space`, with
/// what a version-1.1 root signature string's range gets by default: an
/// SRV's data static while set at execute, its descriptors volatile.
fn root_range(
    kind: D3D12_DESCRIPTOR_RANGE_TYPE,
    register: u32,
    count: u32,
    space: u32,
) -> D3D12_DESCRIPTOR_RANGE1 {
    let data = if kind == D3D12_DESCRIPTOR_RANGE_TYPE_UAV {
        D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
    } else {
        D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
    };
    D3D12_DESCRIPTOR_RANGE1 {
        RangeType: kind,
        NumDescriptors: count,
        BaseShaderRegister: register,
        RegisterSpace: space,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | data,
        OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
    }
}

/// A root descriptor table of the one `range`, seen by `visibility`. The
/// parameter points at `range`, which must outlive the serialization.
fn root_table(
    range: &D3D12_DESCRIPTOR_RANGE1,
    visibility: D3D12_SHADER_VISIBILITY,
) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: 1,
                pDescriptorRanges: range,
            },
        },
        ShaderVisibility: visibility,
    }
}

/// A root parameter of `count` 32-bit constants at `b<register>`.
fn root_constants(register: u32, count: u32) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: register,
                RegisterSpace: 0,
                Num32BitValues: count,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

impl Composer {
    pub(crate) fn new(host: &Host, format: DXGI_FORMAT) -> windows::core::Result<Self> {
        Self::for_device(&host.device, format)
    }

    /// Draws the first plane alone into a swap chain of `format`: for a
    /// plane no swap chain can be copied from (the packed float formats,
    /// and the 8-bit `X8` family, 88/92/93, which `host::swap_format` has
    /// no arm for). [`Composer::record`] is given that plane twice; the
    /// second is unread.
    pub(crate) fn single(host: &Host, format: DXGI_FORMAT) -> windows::core::Result<Self> {
        Self::with_entry(&host.device, format, "ps_single")
    }

    /// The back buffer format its pipeline draws into.
    pub(crate) fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    fn for_device(
        device: &ID3D12Device,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Self> {
        Self::with_entry(device, format, "ps")
    }

    fn with_entry(
        device: &ID3D12Device,
        format: DXGI_FORMAT,
        entry: &str,
    ) -> windows::core::Result<Self> {
        let vs = step("compile vs", compile("vs", "vs_5_1"))?;
        let ps = step("compile ps", compile(entry, "ps_5_1"))?;
        let root = step("root signature", root_signature(device))?;
        // SAFETY: the code bytes live through the call.
        unsafe {
            let code = |b: &[u8]| D3D12_SHADER_BYTECODE {
                pShaderBytecode: b.as_ptr().cast(),
                BytecodeLength: b.len(),
            };
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs),
                PS: code(&ps),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            desc.RTVFormats[0] = format;
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask =
                D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let pso = step("pipeline state", device.CreateGraphicsPipelineState(&desc))?;
            Ok(Composer {
                root,
                pso,
                views: Vec::new(),
                step: device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                format,
            })
        }
    }

    /// Each presenter command-list slot owns its own pair of SRVs. The swap
    /// chain may have several outstanding presents; the slot is selected by
    /// the completion fence, and its descriptors are only overwritten on reuse.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        host: &Host,
        slot: usize,
        list: &ID3D12GraphicsCommandList,
        base: (&ID3D12Resource, DXGI_FORMAT, Placement),
        overlay: Option<(&ID3D12Resource, DXGI_FORMAT, Placement)>,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        // The base plane's colour space (0x28 of the present), which decides
        // whether a refused HDR10 chain still gets PQ decoded for SDR.
        base_space: Option<u32>,
    ) -> windows::core::Result<()> {
        let mut constants = [0u32; CONSTANTS as usize];
        let planes = [Some(base), overlay];
        for (i, plane) in planes.iter().enumerate() {
            let Some((resource, _, placement)) = plane else { continue };
            // SAFETY: a live resource.
            let desc = unsafe { resource.GetDesc() };
            for (k, v) in placement.uv(desc.Width, desc.Height).into_iter().enumerate() {
                constants[i * 8 + k] = v.to_bits();
            }
        }
        constants[16] = u32::from(overlay.is_some());
        constants[17] = shadow_lift().to_bits();
        // [18] and [19] are the compose mode and, when the mode needs one,
        // the interface's paper white; zero and zero is the SDR path.
        // `hdr_paper` is Some exactly when this present's swap chain is
        // R10G10B10A2 with the PQ (HDR10) colour space, which the present
        // path decided before it records this frame; a PQ-tagged plane on a
        // chain that refused it is mode 2, the SDR decode. A base plane in
        // scRGB's word on an FP16 chain is mode 3, whose paper white is the
        // calibration's (read only when the mode needs it, so an SDR present
        // does not touch the HDR path).
        let sc_chain = self.format == DXGI_FORMAT_R16G16B16A16_FLOAT
            && plane_is_scrgb(base_space)
            && scrgb_compose();
        let sc_paper =
            if sc_chain { crate::host::hdr::paper_white() } else { SDR_WHITE_NITS };
        constants[18..].copy_from_slice(&output_constants(
            crate::host::hdr_paper(),
            plane_is_hdr10(base_space),
            sc_chain,
            sc_paper,
        ));
        // What the back buffer is about to hold, for the screenshot's Float16
        // conversion ([`composed_space_of`]): scRGB's word is linear light;
        // every other composed frame is gamma-coded 0..1 values.
        COMPOSED_SPACE.store(composed_space_of(base_space), std::sync::atomic::Ordering::Relaxed);

        while self.views.len() <= slot {
            let heap = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })?
            };
            self.views.push(heap);
        }
        let views = &self.views[slot];
        // SAFETY: an open list; the views are made in slots no frame in flight
        // reads; live textures.
        unsafe {
            let (cpu, gpu) = (
                views.GetCPUDescriptorHandleForHeapStart(),
                views.GetGPUDescriptorHandleForHeapStart(),
            );
            for (i, plane) in planes.iter().enumerate() {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + (i * self.step as usize),
                };
                // No second plane: an empty view (the shader does not read it).
                let (resource, format) = plane.map_or((None, DXGI_FORMAT_R8G8B8A8_UNORM), |(r, f, _)| (Some(r), f));
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                crate::host::settle();
                host.device.CreateShaderResourceView(resource, Some(&desc), at);
            }
            let rtv = host.rtv(Some(back), None);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.SetDescriptorHeaps(&[Some(views.clone())]);
            list.SetGraphicsRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetGraphicsRootDescriptorTable(0, gpu);
            list.SetGraphicsRoot32BitConstants(1, CONSTANTS, constants.as_ptr().cast(), 0);
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            }]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }
}

/// Root constants of the exposure pass: the multiplier, the HDR flag, the
/// size (`{mul, hdr, w, h}`).
const EXPOSURE_CONSTANTS: u32 = 4;

/// The exposure pass: one texel per thread, from the copy of the scene into
/// the scene itself. SDR decodes sRGB, multiplies, encodes and saturates;
/// HDR decodes PQ and encodes it again with no output clamp (the scene is
/// scene-referred, 1.0 = 10,000 nits, so only the multiplier bounds it).
/// Alpha is carried through untouched. The root signature is made in code,
/// not declared here, for the reason [`compile`] gives.
const EXPOSURE_SOURCE: &str = r#"
Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);
cbuffer Exposure : register(b0) {
    float mul;
    uint hdr;
    uint width;
    uint height;
};
float3 srgb_to_linear(float3 c) {
    float3 low = c / 12.92;
    float3 high = pow((c + 0.055) / 1.055, 2.4);
    return lerp(high, low, step(c, 0.04045));
}
float3 linear_to_srgb(float3 c) {
    c = saturate(c);
    float3 low = c * 12.92;
    float3 high = 1.055 * pow(c, 1.0 / 2.4) - 0.055;
    return lerp(high, low, step(c, 0.0031308));
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125);
}
float3 linear_to_pq(float3 linear_) {
    float3 y = saturate(linear_);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
[numthreads(8, 8, 1)]
void cs(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    float4 c = src.Load(int3(id.xy, 0));
    float3 v;
    if (hdr != 0) {
        v = linear_to_pq(pq_to_linear(c.rgb) * mul);
    } else {
        v = linear_to_srgb(srgb_to_linear(saturate(c.rgb)) * mul);
    }
    dst[id.xy] = float4(v, c.a);
}
"#;

/// Recordings of the pass at once: a slot's two views are written again only
/// after this many more, long after the frame that read them has run.
const EXPOSURE_VIEWS: u32 = 32;

struct ExposurePass {
    /// The device it was made on: one per process in play, and one per test.
    device: usize,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    step: u32,
    next: u32,
}
// SAFETY: D3D12 objects are free-threaded; `next` is behind the mutex.
unsafe impl Send for ExposurePass {}

static EXPOSURE_PASS: std::sync::Mutex<Option<ExposurePass>> = std::sync::Mutex::new(None);

/// The copy the pass reads: always left in the copy-destination state, so a
/// list recorded and never submitted cannot leave its state wrong for the
/// next one (a discarded list's commands never run).
struct ExposureTemp {
    device: usize,
    texture: ID3D12Resource,
    width: u64,
    height: u32,
    format: DXGI_FORMAT,
}
// SAFETY: a D3D12 resource is free-threaded.
unsafe impl Send for ExposureTemp {}

static EXPOSURE_TEMP: std::sync::Mutex<Option<ExposureTemp>> = std::sync::Mutex::new(None);

fn compile_exposure() -> windows::core::Result<Vec<u8>> {
    crate::hlsl::compile_for("exposure", EXPOSURE_SOURCE, "cs", "cs_5_1")
}

/// The exposure pass's root signature: the four constants above at `b0`,
/// `t0` as one descriptor table, `u0` as another, all stages.
fn exposure_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    let srv = root_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 1, 0);
    let uav = root_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0, 1, 0);
    let params = [
        root_constants(0, EXPOSURE_CONSTANTS),
        root_table(&srv, D3D12_SHADER_VISIBILITY_ALL),
        root_table(&uav, D3D12_SHADER_VISIBILITY_ALL),
    ];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    // SAFETY: the description points at the live ranges and parameters; the
    // blobs are read in full before they are released.
    unsafe {
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("exposure root signature: {}", String::from_utf8_lossy(text).trim_end_matches('\0'));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

impl ExposurePass {
    fn new(device: &ID3D12Device) -> windows::core::Result<ExposurePass> {
        let cs = compile_exposure()?;
        let root = exposure_root_signature(device)?;
        // SAFETY: the code bytes live through the calls; plain creation.
        unsafe {
            let bytes = cs.as_slice();
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                },
                ..Default::default()
            };
            let pso = device.CreateComputePipelineState(&desc)?;
            let views = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2 * EXPOSURE_VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            Ok(ExposurePass { device: device.as_raw() as usize, root, pso, views, step, next: 0 })
        }
    }
}

/// The typed format the scene is read and written as: its own, or its
/// typeless family's, among those a compute shader can store to. `None` for
/// others (and sRGB, which takes no unordered access view).
fn exposure_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        1 | 2 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        9 | 10 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        23 | 24 => DXGI_FORMAT_R10G10B10A2_UNORM,
        26 => DXGI_FORMAT_R11G11B10_FLOAT,
        27 | 28 => DXGI_FORMAT_R8G8B8A8_UNORM,
        _ => return None,
    })
}

fn exposure_temp_texture(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut texture = None;
    // SAFETY: plain creation; an out pointer of ours.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut texture,
        )?;
    }
    texture.ok_or_else(windows::core::Error::empty)
}

/// Records `resource` from `from` to `to`, if they differ, through the
/// list's counted barrier helper.
fn exposure_move(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource, from: u32, to: u32) {
    if from == to {
        return;
    }
    let barrier = crate::host::transition(
        resource,
        D3D12_RESOURCE_STATES(from as i32),
        D3D12_RESOURCE_STATES(to as i32),
    );
    // SAFETY: an open list and a live texture.
    unsafe { crate::barstat::rb(list, &[barrier]) };
}

/// The live exposure pass: `LVINUX_EXPOSURE` EV over the upscaled scene, in
/// `list`, the list the upscaler recorded into. `output` is the scene, in
/// `state` (the state the upscaler left it in); it is left in `state` again.
/// `hdr`: the scene is PQ-encoded rather than sRGB. Whether anything was
/// recorded: off, no device, or a format without a shader store is a strict
/// no-op (no copy, no dispatch, no transition).
pub(crate) fn expose(
    list: &ID3D12GraphicsCommandList,
    output: &ID3D12Resource,
    state: u32,
    hdr: bool,
) -> bool {
    // The switch promises a strict no-op when off: before any use of the card.
    if !exposure_on() {
        return false;
    }
    let Some(host) = crate::host::host() else {
        once!(warn, "live exposure: LVINUX_EXPOSURE is set but there is no D3D12 device; it is not applied");
        return false;
    };
    expose_recorded(&host.device, list, output, state, hdr, exposure_ev())
}

/// [`expose`] with the multiplier's EV given: the recording, and whether it
/// was recorded.
fn expose_recorded(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    output: &ID3D12Resource,
    state: u32,
    hdr: bool,
    ev: f32,
) -> bool {
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS != D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
    {
        once!(
            warn,
            format = desc.Format.0,
            "live exposure: the upscaled scene is not a texture a shader can write; EV is not applied"
        );
        return false;
    }
    let Some(format) = exposure_format(desc.Format) else {
        once!(warn, format = desc.Format.0, "live exposure: the upscaled scene's format has no shader store; EV is not applied");
        return false;
    };
    let Ok(width) = u32::try_from(desc.Width) else {
        once!(warn, "live exposure: the upscaled scene is wider than the pass's coordinates; EV is not applied");
        return false;
    };
    let height = desc.Height;
    let device_at = device.as_raw() as usize;
    let mut pass = EXPOSURE_PASS.lock().unwrap_or_else(|e| e.into_inner());
    if pass.as_ref().is_none_or(|p| p.device != device_at) {
        match ExposurePass::new(device) {
            Ok(made) => *pass = Some(made),
            Err(e) => {
                once!(warn, error = %e, "live exposure: the pass was not made; EV is not applied");
                return false;
            }
        }
    }
    let Some(pass) = pass.as_mut() else { return false };
    let mut temp = EXPOSURE_TEMP.lock().unwrap_or_else(|e| e.into_inner());
    if temp.as_ref().is_none_or(|t| {
        t.device != device_at || t.width != desc.Width || t.height != desc.Height || t.format != desc.Format
    }) {
        if let Some(old) = temp.take() {
            // The frame in flight may still read it (`LVINUX_BURY_LAG`).
            crate::host::retire_resource(old.texture);
        }
        let texture = match exposure_temp_texture(device, &desc) {
            Ok(texture) => texture,
            Err(e) => {
                once!(warn, error = %e, "live exposure: the scene's copy was not made; EV is not applied");
                return false;
            }
        };
        #[cfg(feature = "diagnostics")]
        {
            crate::book::made(&texture, || format!("live exposure copy {}x{}", width, height));
        }
        *temp = Some(ExposureTemp {
            device: device_at,
            texture,
            width: desc.Width,
            height: desc.Height,
            format: desc.Format,
        });
    }
    let Some(copy) = temp.as_ref() else { return false };
    let slot = pass.next % EXPOSURE_VIEWS;
    pass.next = pass.next.wrapping_add(1);
    let constants = [ev.exp2().to_bits(), u32::from(hdr), width, height];
    // SAFETY: an open list, live resources, a slot no frame in flight reads;
    // every transition below returns the resource to a state its tracker
    // already assumes.
    unsafe {
        let cpu = pass.views.GetCPUDescriptorHandleForHeapStart();
        let gpu = pass.views.GetGPUDescriptorHandleForHeapStart();
        let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu.ptr + ((2 * slot + i) * pass.step) as usize,
        };
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        device.CreateShaderResourceView(&copy.texture, Some(&srv), at(0));
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV::default(),
            },
        };
        device.CreateUnorderedAccessView(output, None, Some(&uav), at(1));
        // The scene out to the copy, both in the states the views need.
        let unordered = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;
        let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST.0 as u32;
        let copy_source = D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32;
        let shader_read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32;
        exposure_move(list, output, state, copy_source);
        // The copy is always left in the copy-destination state, where it is made.
        list.CopyResource(&copy.texture, output);
        exposure_move(list, &copy.texture, copy_dest, shader_read);
        exposure_move(list, output, copy_source, unordered);
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        list.SetComputeRoot32BitConstants(0, EXPOSURE_CONSTANTS, constants.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: gpu.ptr + u64::from(2 * slot * pass.step),
        });
        list.SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: gpu.ptr + u64::from((2 * slot + 1) * pass.step),
        });
        list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
        // What reads the scene next sees all of it; then its own state back.
        crate::barstat::rb(list, &[crate::host::uav_barrier(output)]);
        exposure_move(list, output, unordered, state);
        exposure_move(list, &copy.texture, shader_read, copy_dest);
    }
    true
}

/// Select a legal float-sampled view of a display plane, preserving a typed
/// resource's format. Typeless resources use the corresponding display type.
/// sRGB planes are read as plain UNORM: the bytes go to the screen as they
/// are, as a one-plane present's copy does, not decoded to linear first.
pub(crate) fn view(d: &D3D12_RESOURCE_DESC) -> Option<DXGI_FORMAT> {
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return None;
    }
    match d.Format.0 {
        9 => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        23 => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        27 | 29 => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        90 | 91 => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        92 | 93 => Some(DXGI_FORMAT_B8G8R8X8_UNORM),
        10 | 11 | 13 | 24 | 26 | 28 | 31 | 67 | 87 | 88 => Some(d.Format),
        _ => None,
    }
}

#[cfg(test)]
mod pq_tests {
    use super::*;

    /// SMPTE ST 2084, table values: nits and the 10-bit full-range code.
    #[test]
    fn pq_matches_st_2084() {
        for (nits, code) in
            [(80.0, 497), (100.0, 520), (203.0, 594), (400.0, 668), (1000.0, 769), (10000.0, 1023)]
        {
            assert_eq!((linear_to_pq(nits / 10000.0) * 1023.0).round() as u32, code, "{nits} nits");
        }
    }

    /// The curve round-trips across the whole range in both directions: a
    /// linear value through PQ and back, and a PQ signal through linear and
    /// back, within 1e-6. (The worst point is PQ's non-zero zero: code 0
    /// decodes to linear 0 and re-encodes to 7.31e-7.) Sabotage: change a
    /// PQ constant or drop the `max(p - PQ_C1, 0)` and a grid point goes red.
    #[test]
    fn pq_round_trips_on_a_grid() {
        for i in 0..=1000 {
            let x = f64::from(i) / 1000.0;
            let linear = pq_to_linear(linear_to_pq(x));
            assert!((linear - x).abs() < 1e-6, "linear {x} -> {linear}");
            let signal = linear_to_pq(pq_to_linear(x));
            assert!((signal - x).abs() < 1e-6, "PQ {x} -> {signal}");
        }
    }

    /// The gamut matrix on known linear BT.709 colours: the primaries,
    /// white, and a mid colour. Expected values generated with
    /// `python3 -c` from the seven digits above (2026-12-08), before this
    /// test was written. Sabotage: change one digit of `P709_TO_P2020` and
    /// a case goes red (the shader-source test goes red as well).
    #[test]
    fn the_matrix_maps_the_known_primaries() {
        let apply = |v: [f64; 3]| -> [f64; 3] {
            std::array::from_fn(|r| (0..3).map(|k| P709_TO_P2020[r][k] * v[k]).sum())
        };
        for (given, expected) in [
            ([1.0, 0.0, 0.0], [0.6274039, 0.0690973, 0.0163914]),
            ([0.0, 1.0, 0.0], [0.3292830, 0.9195404, 0.0880133]),
            ([0.0, 0.0, 1.0], [0.0433131, 0.0113623, 0.8955953]),
            ([1.0, 1.0, 1.0], [1.0, 1.0, 1.0]),
            ([0.5, 0.25, 0.125], [0.4014368375, 0.2658540375, 0.1421484375]),
        ] {
            let actual = apply(given);
            for (a, e) in actual.iter().zip(expected) {
                assert!((*a - e).abs() < 1e-9, "{given:?} -> {actual:?}, expected {expected:?}");
            }
        }
    }

    /// The output mode decides the composer's output from three facts: whether
    /// the chain is presenting HDR10 (the paper white is `Some`), whether the
    /// base plane is tagged HDR10 (colour space 12), and whether it is tagged
    /// scRGB (colour space 1) with the switch on. An HDR10 chain composes in
    /// PQ at its paper white whatever the tag; a PQ-tagged plane on a chain
    /// that refused HDR10 is decoded to SDR at BT.2408's 203 nits; an scRGB
    /// chain composes in linear light at the interface's paper white (mode 3,
    /// the `sc_paper` constant); anything else is the untouched SDR path.
    ///
    /// Sabotage: drop the `plane_hdr10` term and the (None, true) row goes
    /// red; hard-code 203 for the chain and the 260 row goes red; set mode 1
    /// unconditionally and both SDR rows go red; drop the `sc_chain` arm and
    /// the scRGB row reads [0, 0]; give mode 3 a fixed 203 and the 260-nit
    /// scRGB row goes red.
    #[test]
    fn the_output_constants_follow_the_chain_and_the_plane() {
        for ((paper, tagged, sc), expected) in [
            ((Some(203.0), true, false), [1, 203f32.to_bits()]),
            ((Some(203.0), false, false), [1, 203f32.to_bits()]),
            ((Some(260.0), true, false), [1, 260f32.to_bits()]),
            ((Some(260.0), false, false), [1, 260f32.to_bits()]),
            ((None, true, false), [2, SDR_WHITE_NITS.to_bits()]),
            ((None, false, false), [0, 0]),
            ((None, false, true), [3, 203f32.to_bits()]),
            ((None, false, true), [3, 260f32.to_bits()]),
        ] {
            let sc_paper = expected[1];
            assert_eq!(
                output_constants(paper, tagged, sc, f32::from_bits(sc_paper)),
                expected,
                "paper {paper:?}, plane tagged {tagged}, scRGB chain {sc}"
            );
        }
        // The HDR10 chain's answer wins over the tag: on an HDR10 chain an
        // untagged plane still gets the PQ output (its SDR-interface lift).
        assert_eq!(
            output_constants(Some(203.0), true, false, SDR_WHITE_NITS),
            output_constants(Some(203.0), false, false, SDR_WHITE_NITS)
        );
        assert_ne!(
            output_constants(None, true, false, SDR_WHITE_NITS),
            output_constants(None, false, false, SDR_WHITE_NITS)
        );
        // The switch off is the pre-fix path: the scRGB row collapses to the
        // straight SDR blend.
        assert_eq!(output_constants(None, false, false, SDR_WHITE_NITS), [0, 0]);
        // The tags are queue's colour-space words exactly, not any HDR-ish
        // value.
        assert!(plane_is_hdr10(Some(crate::queue::COLOR_SPACE_HDR10)));
        for space in [None, Some(0), Some(1), Some(11), Some(13), Some(0x28)] {
            assert!(!plane_is_hdr10(space), "{space:?}");
        }
        assert!(plane_is_scrgb(Some(crate::queue::COLOR_SPACE_SCRGB)));
        for space in [None, Some(0), Some(crate::queue::COLOR_SPACE_HDR10), Some(11)] {
            assert!(!plane_is_scrgb(space), "{space:?}");
        }
    }

    /// Mode 3's encode in f64: the interface's gamma 2.2 at its paper white,
    /// expressed in scRGB's 80-nit units, so white is `paper / 80` (2.5375
    /// at 203 nits, 3.25 at 260) rather than 1.0, which read as an 80-nit
    /// interface on an HDR desktop. A mid grey follows the same curve, not
    /// its code value. Sabotage: use 1.0 as white and the first two
    /// assertions go red; decode with the exact sRGB curve and the grey goes
    /// red (0.5431 against 0.5523).
    #[test]
    fn an_scrgb_chain_lifts_the_interface_at_its_paper_white() {
        let white = |paper: f64| interface_linear(1.0) * paper / 80.0;
        assert_eq!(white(203.0), 2.5375);
        assert_eq!(white(260.0), 3.25);
        let grey = interface_linear(0.5) * 203.0 / 80.0;
        assert!((grey - 0.217_637_6 * 2.5375).abs() < 1e-6, "{grey}");
        assert!((grey - 0.214_041_1 * 2.5375).abs() > 1e-4, "the grey is the sRGB curve, not gamma 2.2");
        // The composer and the glyphs share the one decode.
        assert_eq!(interface_linear(0.5), 0.5f64.powf(2.2));
        assert_eq!(interface_linear(0.0), 0.0);
        assert_eq!(interface_linear(1.0), 1.0);
        assert_eq!(interface_linear(f64::NAN), 0.0, "a NaN code decodes to black, not a panic");
    }

    /// The shadow lift reaches the PQ path. On HDR10 the scene arrives as PQ
    /// codes and `ps_pq` returns before the SDR path's blend, so the lift has
    /// to be applied to the codes there and before the decode; without it
    /// `LVINUX_SHADOW_LIFT` was inert on every HDR10 present while the live
    /// F1 slider promised otherwise. Sabotage: delete the `coded +=` line
    /// from `ps_pq` and this test goes red.
    #[test]
    fn the_shadow_lift_reaches_the_pq_path() {
        let start = SOURCE.find("float4 ps_pq(").expect("the shader lost ps_pq");
        let end = SOURCE[start..].find("float4 ps(").expect("the shader lost ps") + start;
        let pq = &SOURCE[start..end];
        assert!(pq.contains("shadow_lift"), "ps_pq lost the shadow lift");
        assert!(pq.contains("coded += shadow_lift * dark * dark;"), "the lift is not the SDR path's statement");
        let lift = pq.find("shadow_lift").expect("no lift");
        let decode = pq.find("pq_to_linear(coded)").expect("the lift is not applied before the decode");
        assert!(lift < decode, "the lift must land on the PQ codes, before pq_to_linear");
        // And mode 3 keeps the scene linear: the highlight-preserving guard,
        // the 80-nit unit, and the linear blend.
        assert!(SOURCE.contains("if (mode == 3)"), "the shader lost the scRGB output mode");
        assert!(SOURCE.contains("paper_white / 80.0"), "the scRGB interface is not scaled to its 80-nit units");
        assert!(SOURCE.contains("nan3(s.rgb)"), "the scRGB scene lost its non-finite guard");
        assert!(SOURCE.contains("float3 l = ui * a + nan3(s.rgb) * (1 - a);"), "the scRGB blend changed");
    }

    /// Mode 3's shadow lift, in f64: the lift is added to gamma-2.2 code and
    /// the curve is re-encoded, exactly as the SDR path below `ps` does, so
    /// the visible change is the SDR intent, not a linear add. At black
    /// `dark` is 1 and the result is `0.12^2.2`; at linear 0.02 it is
    /// weighted by `dark^2` (0.438394...) to 0.036311..., not the 0.065131
    /// an unweighted code add would give; at linear 2.0 `dark` is 0 and the
    /// scene is untouched; lift 0 is the identity. Sabotage: weight with
    /// `dark` instead of `dark * dark`, add the lift linearly, or drop the
    /// round trip, and one of these numbers goes red.
    #[test]
    fn the_scrgb_shadow_lift_lands_in_code_space() {
        let lifted = |lin: f64, lift: f64| -> f64 {
            let c = lin.max(0.0).powf(1.0 / 2.2);
            let dark = (1.0 - 2.0 * c).clamp(0.0, 1.0);
            let delta = lift * dark * dark;
            lin + ((c + delta).powf(2.2) - c.powf(2.2))
        };
        // At black the whole code lift lands: `dark == 1`.
        assert_eq!(lifted(0.0, 0.12), 0.12f64.powf(2.2));
        // Dark grey: `dark == 0.662113...`, so `dark^2 == 0.438394...`.
        assert!((lifted(0.02, 0.12) - 0.036_311_180_248_966_5).abs() < 1e-12);
        assert!((lifted(0.02, 0.12) - (0.02f64.powf(1.0 / 2.2) + 0.12).powf(2.2)).abs() > 1e-3);
        // Code 0.5 and above is the highlight the slider must not touch.
        assert_eq!(lifted(2.0, 0.12), 2.0);
        // A zero lift is the identity across the curve, clamped included.
        for lin in [0.0, 0.02, 0.1, 1.0, 2.0, 8.0] {
            assert_eq!(lifted(lin, 0.0), lin, "{lin}");
        }
    }

    /// The shader compiles as one unit: `o` is read by the mode-1 call and
    /// by the mode-3 branch, so its declaration must precede the first
    /// `if (mode ==`, or dxc fails every entry with `use of undeclared
    /// identifier 'o'` and every `Composer::new` returns Err. And the mode-3
    /// shadow lift must sit inside that branch, before the linear blend, or
    /// `LVINUX_SHADOW_LIFT` stays inert on scRGB presents. Sabotage: move
    /// the declaration back below its uses, delete a lift statement, or
    /// move the lift after the blend, and this test goes red.
    #[test]
    fn the_shader_declares_the_overlay_before_use_and_lifts_mode_three() {
        let start = SOURCE.find("float4 ps(V v) : SV_Target {").expect("the shader lost ps");
        let ps = &SOURCE[start..];
        let declare = ps
            .find("float4 o = has_over != 0 ? plane(over, over_source, over_place, v.uv) : 0;")
            .expect("ps does not declare the overlay");
        let first_branch = ps.find("if (mode == 1)").expect("the shader lost the PQ output mode");
        assert!(declare < first_branch, "the overlay is declared after the branch that reads it");
        assert!(ps.contains("return ps_pq(s, o);"), "mode 1 no longer passes the sampled overlay");
        let branch = ps.find("if (mode == 3)").expect("the shader lost the scRGB output mode");
        let end = ps[branch..].find("if (mode == 2)").expect("the shader lost the refused-chain decode") + branch;
        let mode3 = &ps[branch..end];
        for statement in [
            "float3 c = pow(max(nan3(s.rgb), 0.0), 1.0 / 2.2);",
            "float dark = saturate(1.0 - 2.0 * max(c.r, max(c.g, c.b)));",
            "float3 delta = shadow_lift * dark * dark;",
            "s.rgb += pow(c + delta, 2.2) - pow(c, 2.2);",
        ] {
            assert!(mode3.contains(statement), "mode 3 lost the shadow-lift statement: {statement}");
        }
        let lift = mode3.find("s.rgb += pow(c + delta, 2.2) - pow(c, 2.2);").expect("no mode-3 lift");
        let blend = mode3.find("float3 l = ui * a + nan3(s.rgb) * (1 - a);").expect("no linear blend");
        assert!(lift < blend, "the mode-3 lift must land before the linear blend");
    }

    /// The composed frame's space, as the screenshot's Float16 conversion
    /// reads it: scRGB's word 1 is linear light; the SDR word, HDR10's word
    /// and a plane with no word are gamma-coded. Sabotage: treat every word
    /// as linear and the three coded rows go red.
    #[test]
    fn the_composed_space_gates_the_float_conversion() {
        assert_eq!(composed_space_of(Some(crate::queue::COLOR_SPACE_SCRGB)), FRAME_LINEAR);
        for space in [None, Some(0), Some(crate::queue::COLOR_SPACE_HDR10), Some(11)] {
            assert_eq!(composed_space_of(space), FRAME_CODED, "{space:?}");
        }
    }

    /// A PQ plane on a chain that refused HDR10 is decoded for SDR at
    /// BT.2408's 203-nit graphics white: PQ 594 (203 nits) is white, the
    /// 10,000-nit peak still clips to white, black stays black, and BT.2020
    /// white is BT.709 white through the inverse matrix. The shader carries
    /// the same curve and matrix (`the_shader_carries_the_same_numbers`).
    /// Sabotage: use 10000 as the paper white (the `pq_to_linear` scale) and
    /// the 594 case drops to near black; drop the BT.2020 matrix and the red
    /// case goes red.
    #[test]
    fn a_refused_chain_decodes_pq_to_sdr() {
        let decode = |signal: f64| -> u8 {
            let nits = pq_to_linear(signal) * 10000.0;
            let sdr = (nits / f64::from(SDR_WHITE_NITS)).powf(1.0 / 2.2);
            (sdr.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        // PQ 594 = 203 nits (the shader-source pair the module already pins).
        assert_eq!(decode(594.0 / 1023.0), 255);
        assert_eq!(decode(1023.0 / 1023.0), 255);
        assert_eq!(decode(0.0), 0);
        assert_eq!(decode(100.0 / 1023.0), 13);
        assert_eq!(decode(300.0 / 1023.0), 63);
        assert_eq!(decode(500.0 / 1023.0), 169);
        // BT.2020 white stays BT.709 white; the rounded inverse's rows sum
        // to one within the digits' precision (1.0001, 1.0, 0.9999).
        for row in P2020_TO_P709 {
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 2e-4);
        }
        // And it inverts the forward matrix within the same precision.
        for i in 0..3 {
            for j in 0..3 {
                let product: f64 =
                    (0..3).map(|k| P2020_TO_P709[i][k] * P709_TO_P2020[k][j]).sum();
                let identity = if i == j { 1.0 } else { 0.0 };
                assert!((product - identity).abs() < 5e-5, "row {i} col {j}: {product}");
            }
        }
        // BT.2020's red primary is outside BT.709: its column has negative
        // green and blue lobes, which the shader clips with `max(l, 0)`.
        assert_eq!([P2020_TO_P709[0][0], P2020_TO_P709[1][0], P2020_TO_P709[2][0]], [1.6605, -0.1246, -0.0182]);
    }

    /// The interface's encode in `ps_pq`, in f64: straight gamma-2.2 BT.709
    /// white through the BT.2020 matrix, at the present's paper white, then
    /// PQ. White at 203 nits is code 594 and at 260 nits code 621, so the
    /// encoded interface follows the present's paper white rather than a
    /// fixed one. Sabotage: replace `paper_white / 10000.0` in the shader
    /// with `203.0 / 10000.0` and `the_shader_carries_the_same_numbers`
    /// goes red; change the curve or matrix here and this test does.
    #[test]
    fn paper_white_scales_the_encoded_interface() {
        let white = [1.0f64; 3];
        let encode = |paper: f64| -> [u32; 3] {
            let linear: [f64; 3] = std::array::from_fn(|r| {
                (0..3).map(|k| P709_TO_P2020[r][k] * white[k].powf(2.2)).sum()
            });
            std::array::from_fn(|c| (linear_to_pq(linear[c] * paper / 10000.0) * 1023.0).round() as u32)
        };
        assert_eq!(encode(203.0), [594; 3]);
        assert_eq!(encode(260.0), [621; 3]);
    }

    /// The curve round-trips and clamps what a shader or a readback may hand
    /// it: NaN and out-of-range values have defined ends.
    #[test]
    fn pq_round_trips_and_clamps() {
        for linear in [0.0, 0.001, 0.008, 0.0203, 0.1, 1.0] {
            let round = pq_to_linear(linear_to_pq(linear));
            assert!((round - linear).abs() < 2e-6, "{linear} -> {round}");
        }
        // PQ's zero is code 0, not a zero signal: the curve is offset.
        assert_eq!(linear_to_pq(f64::NAN), linear_to_pq(0.0));
        assert_eq!((linear_to_pq(0.0) * 1023.0).round() as u32, 0);
        assert_eq!(linear_to_pq(2.0), 1.0);
        assert_eq!(pq_to_linear(-1.0), 0.0);
        assert_eq!(pq_to_linear(f64::INFINITY), 0.0);
    }

    /// BT.709 white stays BT.2020 white under the gamut matrix.
    #[test]
    fn the_matrix_keeps_white_white() {
        for row in P709_TO_P2020 {
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-6);
        }
    }

    /// The shader carries the matrices' digits and the curve's constants, and
    /// its cbuffer has room for the compose mode and paper white.
    #[test]
    fn the_shader_carries_the_same_numbers() {
        assert_eq!(CONSTANTS, 20);
        let rows = P709_TO_P2020.map(|row| row.map(|v| format!("{v:.7}")).join(", "));
        for row in &rows {
            assert!(SOURCE.contains(row.as_str()), "the shader lost the matrix row {row}");
        }
        let back = P2020_TO_P709.map(|row| row.map(|v| format!("{v:.4}")).join(", "));
        for row in &back {
            assert!(SOURCE.contains(row.as_str()), "the shader lost the inverse row {row}");
        }
        for (name, value) in
            [("PQ_M1", PQ_M1), ("PQ_M2", PQ_M2), ("PQ_C1", PQ_C1), ("PQ_C2", PQ_C2), ("PQ_C3", PQ_C3)]
        {
            assert!(SOURCE.contains(&format!("{name} = {value}")), "the shader lost {name} = {value}");
        }
        assert!(SOURCE.contains("uint mode; float paper_white;"));
        assert!(SOURCE.contains("ps_pq"));
        // The modes: 1 composes in PQ; 2 decodes a PQ scene for a chain that
        // refused HDR10. Sabotage: drop the `mode == 2` branch and the second
        // check goes red; decode with the forward matrix and the inverse-row
        // check above goes red.
        assert!(SOURCE.contains("if (mode == 1)"), "the shader lost the PQ output mode");
        assert!(SOURCE.contains("if (mode == 2)"), "the shader lost the refused-chain decode");
        assert!(SOURCE.contains("pq_to_sdr"), "the shader lost PQ's SDR decode");
        assert!(
            SOURCE.contains("mul(BT2020_TO_BT709, pq_to_linear(clean(n)))"),
            "the decode no longer takes PQ to BT.709"
        );
        assert!(SOURCE.contains("* (10000.0 / paper_white)"), "the decode no longer scales by the paper white");
        assert!(SOURCE.contains("pow(saturate(max(l, 0.0)), 1.0 / 2.2)"), "the decode no longer encodes gamma 2.2");
        // The interface is the SDR plane: gamma 2.2 straight, BT.2020, at
        // the present's paper white. Sabotage: hard-code the paper white and
        // the second check goes red; decode the interface with the PQ curve
        // (as if it carried a PQ word) and the first does.
        assert!(SOURCE.contains("pow(colour, 2.2)"), "the interface is no longer decoded as gamma 2.2");
        assert!(SOURCE.contains("paper_white / 10000.0"), "the interface is no longer scaled by paper white");
        assert!(SOURCE.contains("mul(BT709_TO_BT2020, "), "the interface is no longer taken to BT.2020");
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::*;

    #[test]
    fn shadow_lift_preserves_highlights_and_opaque_ui_on_warp() {
        use crate::indirect::tests::WarpHarness;
        // Black, dark gray, a bright neutral, a saturated highlight, opaque
        // phone/UI, and a translucent overlay over black, respectively.
        let scenes = [
            [0.0; 4],
            [0.1, 0.1, 0.1, 1.0],
            [0.8, 0.8, 0.8, 1.0],
            [0.8, 0.0, 0.0, 1.0],
            [0.0; 4],
            [0.0; 4],
        ];
        let overlays = [
            [0.0; 4],
            [0.0; 4],
            [0.0; 4],
            [0.0; 4],
            [0.1, 0.2, 0.3, 1.0],
            [0.0, 0.25, 0.0, 0.5],
        ];
        for lift in [0.0f32, 0.03, 0.12, 0.3] {
            let mut gpu = WarpHarness::new().expect("a D3D12 WARP adapter");
            let format = DXGI_FORMAT_R8G8B8A8_UNORM;
            let composer = Composer::for_device(&gpu.device, format).unwrap();
            let (readback, mapped, _) = gpu.shared_buffer(256);
            // SAFETY: every resource and descriptor remains alive until the
            // harness fence completes; all transitions and view formats agree.
            unsafe {
                let texture = || {
                    let mut texture = None;
                    gpu.device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: D3D12_HEAP_TYPE_DEFAULT,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                                Width: 6,
                                Height: 1,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                Format: format,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                                ..Default::default()
                            },
                            D3D12_RESOURCE_STATE_RENDER_TARGET,
                            None,
                            &mut texture,
                        )
                        .unwrap();
                    texture.unwrap()
                };
                let base: ID3D12Resource = texture();
                let overlay = texture();
                let output = texture();
                let rtvs: ID3D12DescriptorHeap = gpu
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                        NumDescriptors: 3,
                        ..Default::default()
                    })
                    .unwrap();
                let views: ID3D12DescriptorHeap = gpu
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        ..Default::default()
                    })
                    .unwrap();
                let rtv_step = gpu
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)
                    as usize;
                let rtv = |i| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: rtvs.GetCPUDescriptorHandleForHeapStart().ptr + i * rtv_step,
                };
                let l = &gpu.list;
                for (i, resource) in [&base, &overlay, &output].iter().enumerate() {
                    gpu.device.CreateRenderTargetView(*resource, None, rtv(i));
                }
                for (i, colors) in [&scenes, &overlays].iter().enumerate() {
                    for (x, color) in colors.iter().enumerate() {
                        l.ClearRenderTargetView(
                            rtv(i),
                            color,
                            Some(&[windows::Win32::Foundation::RECT {
                                left: x as i32,
                                right: x as i32 + 1,
                                top: 0,
                                bottom: 1,
                            }]),
                        );
                    }
                }
                let srv_step = gpu
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                for (i, resource) in [&base, &overlay].iter().enumerate() {
                    gpu.device.CreateShaderResourceView(
                        *resource,
                        None,
                        D3D12_CPU_DESCRIPTOR_HANDLE {
                            ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + i * srv_step,
                        },
                    );
                }
                crate::barstat::rb(l, &[
                    crate::host::transition(
                        &base,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    ),
                    crate::host::transition(
                        &overlay,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    ),
                ]);
                l.OMSetRenderTargets(1, Some(&rtv(2)), false, None);
                l.SetDescriptorHeaps(&[Some(views.clone())]);
                l.SetGraphicsRootSignature(&composer.root);
                l.SetPipelineState(&composer.pso);
                // Both planes whole over the whole screen, then the lift.
                let mut constants = [0u32; CONSTANTS as usize];
                for (i, v) in Placement::WHOLE.uv(1, 1).into_iter().cycle().take(16).enumerate() {
                    constants[i] = v.to_bits();
                }
                constants[16] = 1;
                constants[17] = lift.to_bits();
                l.SetGraphicsRootDescriptorTable(0, views.GetGPUDescriptorHandleForHeapStart());
                l.SetGraphicsRoot32BitConstants(1, CONSTANTS, constants.as_ptr().cast(), 0);
                l.IASetPrimitiveTopology(
                    windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                );
                l.RSSetViewports(&[D3D12_VIEWPORT {
                    Width: 6.0,
                    Height: 1.0,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]);
                l.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                    left: 0,
                    right: 6,
                    top: 0,
                    bottom: 1,
                }]);
                l.DrawInstanced(3, 1, 0, 0);
                crate::barstat::rb(l, &[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                let destination = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: 6,
                                Height: 1,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&output),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                l.CopyTextureRegion(&destination, 0, 0, 0, &source, None);
                gpu.submit_and_wait();
                let actual = std::slice::from_raw_parts(mapped, 24);
                // Render-target clears quantize the input before composition.
                let quantize = |v: f32| (v * 255.0).round() / 255.0;
                for x in 0..6 {
                    let s = scenes[x].map(quantize);
                    let o = overlays[x].map(quantize);
                    let dark = (1.0 - 2.0 * s[0].max(s[1]).max(s[2])).clamp(0.0, 1.0);
                    for channel in 0..4 {
                        let expected = if channel == 3 {
                            255
                        } else {
                            ((o[channel] + (s[channel] + lift * dark * dark) * (1.0 - o[3]))
                                .clamp(0.0, 1.0)
                                * 255.0)
                                .round() as u8
                        };
                        assert!(
                            actual[x * 4 + channel].abs_diff(expected) <= 1,
                            "lift={lift}, pixel={x}, channel={channel}: {actual:?}, expected {expected}"
                        );
                    }
                }
                eprintln!("shadow lift {lift}: WARP RGBA {actual:?}");
            }
        }
    }

    /// The exposure pass on the software adapter: sRGB decode→multiply→
    /// encode for an 8-bit scene, PQ decode→multiply→encode for a 16-bit
    /// float one, each at +1 and −1 EV. The copy, the dispatch and every
    /// transition are the recording's own, as in play. Sabotage: replace
    /// `* mul` with `* 1.0` in the HLSL and the +1 EV cases read more than a
    /// code off (red).
    #[test]
    fn exposure_multiplies_the_scene_on_warp() {
        use crate::indirect::tests::WarpHarness;
        let Some(mut gpu) = WarpHarness::new() else {
            eprintln!("skipping live exposure: no D3D12 WARP adapter");
            return;
        };
        for (format, hdr, values) in [
            (DXGI_FORMAT_R8G8B8A8_UNORM, false, [0.0f32, 0.25, 0.6, 1.0]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, true, [0.0, 0.25, 0.5, 1.0]),
        ] {
            for ev in [1.0f32, -1.0] {
                check_exposure(&mut gpu, format, hdr, values, ev);
            }
        }
    }

    fn exposure_test_texture(
        device: &ID3D12Device,
        format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
        state: D3D12_RESOURCE_STATES,
        width: u64,
    ) -> ID3D12Resource {
        let mut texture = None;
        // SAFETY: plain creation; an out pointer of ours.
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: width,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Flags: flags,
                        ..Default::default()
                    },
                    state,
                    None,
                    &mut texture,
                )
                .unwrap();
        }
        texture.unwrap()
    }

    fn check_exposure(
        gpu: &mut crate::indirect::tests::WarpHarness,
        format: DXGI_FORMAT,
        hdr: bool,
        values: [f32; 4],
        ev: f32,
    ) {
        let unordered = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        // The scene, cleared a texel at a time to the values above.
        let scene = exposure_test_texture(
            &gpu.device,
            format,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            4,
        );
        // SAFETY: plain creation and clears; live resources on an open list.
        unsafe {
            let rtvs: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
            gpu.device.CreateRenderTargetView(&scene, None, rtv);
            for (x, value) in values.iter().enumerate() {
                let rect = windows::Win32::Foundation::RECT {
                    left: x as i32,
                    right: x as i32 + 1,
                    top: 0,
                    bottom: 1,
                };
                gpu.list.ClearRenderTargetView(rtv, &[*value, *value, *value, 1.0], Some(&[rect]));
            }
        }
        let output = exposure_test_texture(
            &gpu.device,
            format,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            unordered,
            4,
        );
        assert!(
            expose_recorded(&gpu.device, &gpu.list, &output, unordered.0 as u32, hdr, ev),
            "{format:?}, {ev} EV: not recorded"
        );
        // SAFETY: an open list, live resources; the readback buffer stays
        // alive (and mapped) until the submission that filled it has run.
        unsafe {
            // What the title's next reader finds: the scene in the state it had.
            crate::barstat::rb(&gpu.list, &[crate::host::transition(
                &output,
                unordered,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, footprint) = crate::capture::read_back(&gpu.device, &gpu.list, &output).unwrap();
            gpu.submit_and_wait();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let mul = ev.exp2();
            if hdr {
                // 16-bit floats: the PQ of the multiplied scene, ±half's precision.
                let words = std::slice::from_raw_parts(start.cast::<u16>(), 16);
                for x in 0..4 {
                    let expected = pq_encode(pq_to_linear(values[x]) * mul);
                    let actual = half(words[x * 4]) as f32;
                    assert!(
                        (actual - expected).abs() <= 0.002,
                        "{ev} EV, texel {x}: {actual}, expected {expected}"
                    );
                    assert_eq!(half(words[x * 4 + 3]), 1.0);
                }
                eprintln!("exposure {ev} EV (PQ): halves {:?}", &words[..16]);
            } else {
                let bytes = std::slice::from_raw_parts(start, 16);
                for x in 0..4 {
                    let source = (values[x].clamp(0.0, 1.0) * 255.0).round() / 255.0;
                    let expected = (srgb_encode(srgb_decode(source) * mul) * 255.0).round() as u8;
                    assert!(
                        bytes[x * 4].abs_diff(expected) <= 1,
                        "{ev} EV, texel {x}: {}, expected {expected}",
                        bytes[x * 4]
                    );
                    assert_eq!(bytes[x * 4 + 3], 255);
                }
                eprintln!("exposure {ev} EV (sRGB): RGBA {bytes:?}");
            }
            buffer.Unmap(0, None);
        }
    }

    /// The HLSL's transfer functions, for the readback's expected values.
    fn srgb_decode(c: f32) -> f32 {
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }

    fn srgb_encode(c: f32) -> f32 {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
    }

    fn pq_to_linear(pq: f32) -> f32 {
        let p = pq.max(0.0).powf(1.0 / 78.84375);
        let num = (p - 0.8359375).max(0.0);
        let den = (18.851_563 - 18.6875 * p).max(1e-6);
        (num / den).powf(1.0 / 0.159_301_76)
    }

    fn pq_encode(linear: f32) -> f32 {
        let y = linear.clamp(0.0, 1.0);
        let p = y.powf(0.159_301_76);
        ((0.8359375 + 18.851_563 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
    }

    /// An IEEE half as f32: what a float target's readback gives.
    fn half(bits: u16) -> f32 {
        let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
        let exponent = (bits >> 10) & 0x1f;
        let fraction = f32::from(bits & 0x3ff);
        match exponent {
            0 => sign * fraction * 2f32.powi(-24),
            31 if fraction == 0.0 => sign * f32::INFINITY,
            31 => f32::NAN,
            _ => sign * (1.0 + fraction / 1024.0) * 2f32.powi(i32::from(exponent) - 15),
        }
    }

    #[test]
    fn composes_scaled_premultiplied_plane_on_gpu() {
        check_composite(DXGI_FORMAT_R8G8B8A8_UNORM);
    }

    #[test]
    fn composes_bgrx_scene_with_rgba_overlay() {
        check_composite(DXGI_FORMAT_B8G8R8X8_UNORM);
    }

    #[test]
    fn bgrx_plane_selects_a_typed_view() {
        for (storage, expected) in [
            (DXGI_FORMAT_B8G8R8X8_TYPELESS, DXGI_FORMAT_B8G8R8X8_UNORM),
            (DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM),
            (
                DXGI_FORMAT_B8G8R8X8_UNORM_SRGB,
                DXGI_FORMAT_B8G8R8X8_UNORM_SRGB,
            ),
        ] {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                DepthOrArraySize: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Format: storage,
                ..Default::default()
            };
            assert_eq!(view(&desc), Some(expected));
        }
    }

    fn check_composite(base_format: DXGI_FORMAT) {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping display-plane readback: no D3D12 device");
            return;
        };
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut compositor = Composer::new(host, format).unwrap();
        let list = host.new_list().unwrap();
        let texture = |width: u64, format: DXGI_FORMAT| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        // A half-red base at one resolution. The overlay at output resolution
        // contains transparent, half-opaque green and fully opaque blue pixels.
        let base = texture(1, base_format);
        let overlay = texture(3, format);
        let output = texture(3, format);
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let cmds = &list.list;
        unsafe {
            cmds.ClearRenderTargetView(host.rtv(Some(&base), None), &[0.5, 0.0, 0.0, 1.0], None);
            let overlay_rtv = host.rtv(Some(&overlay), None);
            let colors = [
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.5, 0.0, 0.5],
                [0.0, 0.0, 1.0, 1.0],
            ];
            for (i, color) in colors.iter().enumerate() {
                let rect = windows::Win32::Foundation::RECT {
                    left: i as i32,
                    right: i as i32 + 1,
                    top: 0,
                    bottom: 1,
                };
                cmds.ClearRenderTargetView(overlay_rtv, color, Some(&[rect]));
            }
            crate::barstat::rb(cmds, &[
                crate::host::transition(&base, target, read),
                crate::host::transition(&overlay, target, read),
            ]);
            compositor
                .record(
                    host,
                    0,
                    cmds,
                    (&base, view(&base.GetDesc()).expect("sampled display plane"), Placement::WHOLE),
                    Some((&overlay, format, Placement::WHOLE)),
                    &output,
                    (3, 1),
                    None,
                )
                .unwrap();
            crate::barstat::rb(cmds, &[crate::host::transition(
                &output,
                target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, footprint) =
                crate::capture::read_back(&host.device, cmds, &output).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let pixels: [u8; 12] = std::slice::from_raw_parts(start, 12).try_into().unwrap();
            buffer.Unmap(0, None);
            for (actual, expected) in pixels
                .iter()
                .zip([128, 0, 0, 255, 64, 128, 0, 255, 0, 0, 255, 255])
            {
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "unexpected composite {pixels:?}"
                );
            }
            eprintln!("D3D12 display-plane readback RGBA: {pixels:?}");
        }
    }

    /// One plane, part of it shown (a dynamic resolution's source
    /// rectangle), then all of it in the right half of the screen.
    #[test]
    fn shows_a_planes_source_rectangle_in_its_place() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping display-plane readback: no D3D12 device");
            return;
        };
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut composer = Composer::new(host, format).unwrap();
        let texture = |width: u64| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            // SAFETY: a description and an out pointer of ours.
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        let mut shown = |placement: Placement| -> [u8; 8] {
            let list = host.new_list().unwrap();
            // Red, green, blue, white.
            let base = texture(4);
            let output = texture(2);
            let (target, read) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            let cmds = &list.list;
            // SAFETY: an open list and live textures of ours.
            unsafe {
                let rtv = host.rtv(Some(&base), None);
                let colors = [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]];
                for (i, color) in colors.iter().enumerate() {
                    let rect = windows::Win32::Foundation::RECT { left: i as i32, right: i as i32 + 1, top: 0, bottom: 1 };
                    cmds.ClearRenderTargetView(rtv, color, Some(&[rect]));
                }
                cmds.ResourceBarrier(&[crate::host::transition(&base, target, read)]);
                composer.record(host, 0, cmds, (&base, format, placement), None, &output, (2, 1), None).unwrap();
                cmds.ResourceBarrier(&[crate::host::transition(&output, target, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let (buffer, footprint) = crate::capture::read_back(&host.device, cmds, &output).unwrap();
                list.close();
                host.execute(&[&list]);
                host.device.GetDeviceRemovedReason().unwrap();
                let mut mapped = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut mapped)).unwrap();
                let start = mapped.cast::<u8>().add(footprint.Offset as usize);
                let pixels = std::slice::from_raw_parts(start, 8).try_into().unwrap();
                buffer.Unmap(0, None);
                eprintln!("crop-readback {pixels:?}");
                pixels
            }
        };
        // Texels 1 and 2 (green, blue) over the two pixels of the screen.
        assert_eq!(
            shown(Placement { source: Some([1, 0, 3, 1]), dest: None }),
            [0, 255, 0, 255, 0, 0, 255, 255]
        );
        // The first texel alone, in the right half: black, then red.
        assert_eq!(
            shown(Placement { source: Some([0, 0, 1, 1]), dest: Some([0.5, 0.0, 1.0, 1.0]) }),
            [0, 0, 0, 255, 255, 0, 0, 255]
        );
        // Linear filtering inside a three-texel crop still mixes neighbours.
        assert_eq!(
            shown(Placement { source: Some([0, 0, 3, 1]), dest: None }),
            [191, 64, 0, 255, 0, 64, 191, 255]
        );
        // Enlarge the green texel to fill the screen. Neither excluded
        // neighbour (red on its left, blue on its right) belongs in it.
        assert_eq!(
            shown(Placement { source: Some([1, 0, 2, 1]), dest: None }),
            [0, 255, 0, 255, 0, 255, 0, 255]
        );
    }
}

#[cfg(test)]
mod placement_tests {
    use super::Placement;

    #[test]
    fn placements_are_texture_coordinates_and_screen_fractions() {
        assert!(Placement::WHOLE.is_whole(1920, 1080));
        // A source rectangle that is the whole texture is whole too.
        let all = Placement { source: Some([0, 0, 1920, 1080]), dest: Some([0.0, 0.0, 1.0, 1.0]) };
        assert!(all.is_whole(1920, 1080));
        // A dynamic resolution's 1280x720 of a 1920x1080 texture.
        let part = Placement { source: Some([0, 0, 1280, 720]), dest: None };
        assert!(!part.is_whole(1920, 1080));
        let uv = part.uv(1920, 1080);
        assert!((uv[2] - 2.0 / 3.0).abs() < 1e-6 && (uv[3] - 2.0 / 3.0).abs() < 1e-6, "{uv:?}");
        assert_eq!(&uv[4..], &[0.0, 0.0, 1.0, 1.0]);
        let placed = Placement { source: None, dest: Some([0.25, 0.0, 0.75, 1.0]) };
        assert_eq!(placed.uv(8, 8), [0.0, 0.0, 1.0, 1.0, 0.25, 0.0, 0.75, 1.0]);
    }
}

#[cfg(test)]
mod signature_tests {
    use super::*;

    /// The signature made in code is the one the source's `RS` string once
    /// described: param 0 the two plane views as one SRV table for the pixel
    /// stage, param 1 the 20 plane constants (the 8+8 placements, the
    /// overlay flag and lift, and the two output colour-space constants) at
    /// b0 for the pixel stage, and one linear clamping sampler at s0. A
    /// wrong constant count binds the planes' placements as garbage (the
    /// #605 bug), and a wrong visibility is refused where the pipeline is
    /// made.
    #[test]
    fn the_root_signature_matches_the_sources_rs() {
        with_signature_description(|desc| {
            assert_eq!(desc.Version, D3D_ROOT_SIGNATURE_VERSION_1_1);
            // SAFETY: the description's 1.1 arm is filled above, and points
            // at the parameters and sampler that live through this call.
            let (params, samplers) = unsafe {
                let d = &desc.Anonymous.Desc_1_1;
                assert_eq!(d.Flags, D3D12_ROOT_SIGNATURE_FLAG_NONE);
                assert_eq!(d.NumParameters, 2);
                assert_eq!(d.NumStaticSamplers, 1);
                (
                    std::slice::from_raw_parts(d.pParameters, 2),
                    std::slice::from_raw_parts(d.pStaticSamplers, 1),
                )
            };
            // Param 0: both planes as one SRV table, pixel stage.
            assert_eq!(params[0].ParameterType, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE);
            assert_eq!(params[0].ShaderVisibility, D3D12_SHADER_VISIBILITY_PIXEL);
            // SAFETY: param 0 is the descriptor table asserted above.
            let table = unsafe { &params[0].Anonymous.DescriptorTable };
            assert_eq!(table.NumDescriptorRanges, 1);
            // SAFETY: the table's one range is the live `range` above.
            let range = unsafe { &*table.pDescriptorRanges };
            assert_eq!(range.RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_SRV);
            assert_eq!(range.BaseShaderRegister, 0);
            assert_eq!(range.NumDescriptors, 2);
            assert_eq!(range.RegisterSpace, 0);
            assert_eq!(range.OffsetInDescriptorsFromTableStart, D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND);
            assert_eq!(
                range.Flags,
                D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                    | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
            );
            // Param 1: the 20 plane constants at b0, pixel stage.
            assert_eq!(params[1].ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
            assert_eq!(params[1].ShaderVisibility, D3D12_SHADER_VISIBILITY_PIXEL);
            // SAFETY: param 1 is 32-bit constants, asserted above.
            let constants = unsafe { &params[1].Anonymous.Constants };
            assert_eq!(constants.ShaderRegister, 0);
            assert_eq!(constants.RegisterSpace, 0);
            assert_eq!(constants.Num32BitValues, 20);
            // Static sampler s0: linear, clamp, for every stage.
            let sampler = &samplers[0];
            assert_eq!(sampler.Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
            assert_eq!(sampler.AddressU, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
            assert_eq!(sampler.AddressV, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
            assert_eq!(sampler.ShaderRegister, 0);
            assert_eq!(sampler.RegisterSpace, 0);
            assert_eq!(sampler.ShaderVisibility, D3D12_SHADER_VISIBILITY_ALL);
        });
    }

    /// The exposure pass's own signature: the four constants at b0, then
    /// one SRV table at t0 and one UAV table at u0, every stage. A missing
    /// range binds the copy as garbage, and a wrong constant count shifts
    /// the multiplier.
    #[test]
    fn the_exposure_signature_is_four_constants_and_two_tables() {
        // The description is made inside `exposure_root_signature`, which
        // needs a device only at CreateRootSignature; this checks the same
        // layout from the helpers it uses.
        let srv = root_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 1, 0);
        let uav = root_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0, 1, 0);
        let constants = root_constants(0, EXPOSURE_CONSTANTS);
        assert_eq!(EXPOSURE_CONSTANTS, 4);
        assert_eq!(constants.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
        // SAFETY: the parameter is 32-bit constants, asserted above.
        let values = unsafe { &constants.Anonymous.Constants };
        assert_eq!((values.ShaderRegister, values.Num32BitValues), (0, 4));
        assert_eq!(srv.RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_SRV);
        assert_eq!((srv.BaseShaderRegister, srv.NumDescriptors), (0, 1));
        assert_eq!(uav.RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_UAV);
        assert_eq!((uav.BaseShaderRegister, uav.NumDescriptors), (0, 1));
        // The UAV range is volatile data: it is written every recording.
        assert_eq!(uav.Flags, D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE);
    }

    /// The formats the pass decodes: 8- and 10-bit SDR and the 16-bit float
    /// HDR scene. Others (sRGB, which takes no UAV) are refused.
    #[test]
    fn exposure_takes_the_upscalers_store_formats() {
        for (given, wanted) in [
            (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM),
            (DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM),
            (DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT),
            (DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_R16G16B16A16_FLOAT),
        ] {
            assert_eq!(exposure_format(given), Some(wanted), "{given:?}");
        }
        assert_eq!(exposure_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), None);
        assert_eq!(exposure_format(DXGI_FORMAT_B8G8R8A8_UNORM), None);
    }
}

#[cfg(test)]
mod exposure_tests {
    use super::{exposure_ev, exposure_on};
    use std::ffi::OsString;
    use std::sync::Mutex;

    /// The tests here change one process-wide variable: one at a time.
    static TURN: Mutex<()> = Mutex::new(());

    struct Restore(Option<OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: the test still holds `TURN`, and Windows serializes
            // environment access of its own as well.
            unsafe {
                match &self.0 {
                    Some(value) => std::env::set_var("LVINUX_EXPOSURE", value),
                    None => std::env::remove_var("LVINUX_EXPOSURE"),
                }
            }
        }
    }

    fn set(value: Option<&str>) {
        // SAFETY: every writer holds `TURN`.
        unsafe {
            match value {
                Some(value) => std::env::set_var("LVINUX_EXPOSURE", value),
                None => std::env::remove_var("LVINUX_EXPOSURE"),
            }
        }
    }

    /// Read at each call (the menu's live write needs that), clamped to
    /// ±2 EV, and a value no f32 can use is off. Sabotage: widen the clamp
    /// and `2.5` reads 2.5, or drop the finite filter and `nan` reads NaN.
    #[test]
    fn exposure_is_read_each_call_and_clamped_to_two_ev() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = Restore(std::env::var_os("LVINUX_EXPOSURE"));
        for (value, expected) in [
            (None, 0.0),
            (Some("0"), 0.0),
            (Some("0.5"), 0.5),
            (Some("-1.5"), -1.5),
            (Some("2.5"), 2.0),
            (Some("-9"), -2.0),
            (Some("nan"), 0.0),
            (Some("inf"), 0.0),
            (Some("-inf"), 0.0),
            (Some("half a stop"), 0.0),
        ] {
            set(value);
            assert_eq!(exposure_ev(), expected, "{value:?}");
            if expected == 0.0 {
                assert!(!exposure_on(), "{value:?}");
            } else {
                assert!(exposure_on(), "{value:?}");
            }
        }
    }

    /// Exactly 0 (and the dead band around it) is the strict no-op: the
    /// switch the pass checks first. Sabotage: flip the comparison in
    /// `exposure_on` and this fails.
    #[test]
    fn exposure_at_zero_is_the_strict_no_op() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = Restore(std::env::var_os("LVINUX_EXPOSURE"));
        set(Some("0"));
        assert_eq!(exposure_ev(), 0.0);
        assert!(!exposure_on());
        set(Some("-0.00005"));
        assert!(!exposure_on());
        set(Some("0.00005"));
        assert!(!exposure_on());
        // A change made now is seen by the next call: live.
        set(Some("0.25"));
        assert!(exposure_on());
        assert_eq!(exposure_ev(), 0.25);
        set(Some("-2"));
        assert!(exposure_on());
        set(None);
        assert!(!exposure_on());
    }
}
