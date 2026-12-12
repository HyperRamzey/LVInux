//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    /// `aniso_point_mip`: the host filters anisotropically with point mips
    /// ([`aniso_point_mip`]).
    fn host(&self, aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            // Anisotropic with point mips where the host has it, as for
            // static samplers (`lvinux_shader::emit::StaticSampler`);
            // else with linear mips, the nearest.
            0x54 | u32::from(self.mip == 2 || !aniso_point_mip)
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        let min_lod = finite_lod(self.min_lod, 0.0);
        // Without a mip filter the console clamps sampling to `min_lod`.
        let max_lod = if self.mip == 0 {
            min_lod
        } else {
            finite_lod(self.max_lod, min_lod).max(min_lod)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: address_mode(self.address[0]),
            AddressV: address_mode(self.address[1]),
            AddressW: address_mode(self.address[2]),
            MipLODBias: if self.bias.is_nan() {
                0.0
            } else {
                self.bias
                    .clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
            },
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: if reduction == 1 {
                D3D12_COMPARISON_FUNC(self.compare as i32)
            } else {
                D3D12_COMPARISON_FUNC_NEVER
            },
            BorderColor: self.border,
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }
}

struct HeldDevice(#[allow(dead_code)] ID3D12Device);

// SAFETY: `ID3D12Device` is a free-threaded COM object; held only to keep its
// reference count positive so its raw pointer cannot be reused by a new device.
unsafe impl Send for HeldDevice {}
// SAFETY: as above.
unsafe impl Sync for HeldDevice {}

fn query_aniso_point_mip(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    // SAFETY: the feature query writes the structure of the given size.
    // Older runtimes may not recognize OPTIONS19; that means no support.
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS19,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    }
    .is_ok()
        && options.AnisoFilterWithPointMipSupported.as_bool()
}

/// Whether `device` filters anisotropically with point mips
/// (`D3D12_OPTIONS19`, optional): cached per `ID3D12Device` while retaining a
/// COM reference so raw device pointers cannot suffer ABA reuse across
/// temporary test devices. Older runtimes do not know the query, which means no.
pub(crate) fn aniso_point_mip(device: &ID3D12Device) -> bool {
    use std::sync::{OnceLock, RwLock};
    use windows::core::Interface;
    static FIRST: OnceLock<(usize, HeldDevice, bool)> = OnceLock::new();
    let raw = device.as_raw() as usize;
    let &(first_raw, _, first_val) = FIRST.get_or_init(|| {
        (raw, HeldDevice(device.clone()), query_aniso_point_mip(device))
    });
    if first_raw == raw {
        return first_val;
    }
    static OTHERS: RwLock<Vec<(usize, HeldDevice, bool)>> = RwLock::new(Vec::new());
    if let Some(&(_, _, val)) = OTHERS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|&&(d, _, _)| d == raw)
    {
        return val;
    }
    let val = query_aniso_point_mip(device);
    let mut others = OTHERS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, _, existing)) = others.iter().find(|&&(d, _, _)| d == raw) {
        return existing;
    }
    others.push((raw, HeldDevice(device.clone()), val));
    val
}

/// Maps a console address mode (`1..=5`) to host D3D12, falling back to `CLAMP`.
fn address_mode(mode: u32) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        1..=5 => D3D12_TEXTURE_ADDRESS_MODE(mode as i32),
        _ => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    }
}

/// Sanitizes an LOD bound for D3D12, substituting `fallback` for `NaN` and clamping infinities.
fn finite_lod(value: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback
    } else {
        value.clamp(-D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX)
    }
}

/// `LVINUX_MIP_BIAS`: an opt-in texture LOD offset added to the samplers the
/// title makes from its console descriptions, off by default. Unset, empty or
/// unreadable: the title's own bias, the descriptor untouched. (The title's
/// own bias is whatever the title wrote; this stacks on top of it.)
///
/// - `auto`: the DLSS programming guide's advice (`DlssMipLevelBias =
///   NativeBias + log2(render width / display width) - 1.0`), applied only
///   while DLSS is upscaling. The title's own FSR is not detected yet — the
///   hook that would tell this file an upscaler is running ([`set_scale`])
///   has no production caller — so with DLSS off `auto` leaves every sampler
///   at the title's bias. At a 2/3 render scale the offset is -1.585 (720 to
///   1080, 1440 to 2160); at 1/2 it is -2.0.
/// - a float (`-1.5`, `0.5`): that offset, used as it is.
///
/// The offset adds to the title's incoming `MipLODBias` (as [`Fields::host`]
/// sanitizes it) and the sum is clamped to D3D12's
/// `[D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX]`. That range is the
/// floor: a title bias already at the minimum is left as the title made it,
/// and no offset can take a sampler below it.
///
/// Kept as the title made them: comparison samplers (the ones a shadow or
/// depth-stencil test uses), minimum and maximum reduction samplers, samplers
/// with a flat LOD range (no mip filter, or `MinLOD >= MaxLOD`), and point
/// samplers (no linear magnification or minification, not anisotropic).
///
/// The render/display ratio comes from [`set_scale`] (the upscaler's own
/// dispatch; the call is a change-list item outside this file) or, until it
/// is wired, from the crate's read-only DLSS bookkeeping
/// ([`crate::streamline::upscaled_lately`]: the last upscale within two
/// seconds). Samplers made before the first DLSS upscale, or more than two
/// seconds after it, keep the title's bias until they are made again. Ported
/// from vodka
/// `crates/larp-gpu/src/mip_bias.rs` (GPL-3.0-or-later), whose formula
/// follows NVIDIA's DLSS Programming Guide 3.5; same policy as bogdy's
/// `crates/bogdy-gpu/src/mip_bias.rs` (GPL-3.0).
const SWITCH: &str = "LVINUX_MIP_BIAS";

/// The most an offset can be (the size of D3D12's bias range).
const MAX_OFFSET: f32 = 16.0;

/// What `LVINUX_MIP_BIAS` names.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Off,
    Auto,
    Offset(f32),
}

/// The mode a value names; anything unreadable is off, and `0` is off too.
fn parse(value: &str) -> Mode {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        return Mode::Auto;
    }
    match value.parse::<f32>() {
        Ok(v) if v.is_finite() && v != 0.0 => Mode::Offset(v.clamp(-MAX_OFFSET, MAX_OFFSET)),
        _ => Mode::Off,
    }
}

#[cfg(test)]
thread_local! {
    /// [`mode`] for the tests of one thread: the switch is read once per
    /// process, so a test that wants another mode forces it here.
    static TEST_MODE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

/// The mode configured by `LVINUX_MIP_BIAS` at startup.
fn mode() -> Mode {
    #[cfg(test)]
    if let Some(mode) = TEST_MODE.with(std::cell::Cell::get) {
        return mode;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = std::env::var(SWITCH).map_or(Mode::Off, |v| parse(&v));
        if mode != Mode::Off {
            tracing::debug!(?mode, "textures: sampler level bias ({SWITCH})");
        }
        mode
    })
}

/// The scene's width over the display's while an upscaler is active, as f32
/// bits (`0`: off or not known). Written by the upscaler's dispatch through
/// [`set_scale`].
static RENDER_RATIO: AtomicU32 = AtomicU32::new(0);
/// Whether [`set_scale`] has run: after it, its value (including `None`) is
/// the answer; before it, [`render_ratio`] asks the crate's DLSS bookkeeping.
static SCALE_WRITTEN: AtomicBool = AtomicBool::new(false);

/// Updates the render-to-display width ratio used by `LVINUX_MIP_BIAS=auto`:
/// `Some(render_width / display_width)` while an upscaler is active, `None`
/// when it stops. The upscaler's dispatch calls this; until the hook outside
/// this file is wired, the read-only DLSS bookkeeping answers [`render_ratio`]
/// instead.
// The upscaler hook that calls this is a change-list item (outside
// `sampler.rs`); the read-only fallback keeps `auto` useful until it lands.
#[allow(dead_code)]
pub(crate) fn set_scale(ratio: Option<f32>) {
    let bits = ratio
        .filter(|r| r.is_finite() && *r > 0.0)
        .map_or(0, f32::to_bits);
    RENDER_RATIO.store(bits, Ordering::Relaxed);
    SCALE_WRITTEN.store(true, Ordering::Relaxed);
}

fn measured_ratio() -> Option<f32> {
    let bits = RENDER_RATIO.load(Ordering::Relaxed);
    (bits != 0).then(|| f32::from_bits(bits))
}

/// The ratio `auto` uses: [`set_scale`]'s once it has run, else the last
/// DLSS upscale the crate recorded ([`crate::streamline::upscaled_lately`],
/// read-only), else `None` (no upscaler).
fn render_ratio() -> Option<f32> {
    if SCALE_WRITTEN.load(Ordering::Relaxed) {
        return measured_ratio();
    }
    crate::streamline::upscaled_lately().and_then(ratio_from_last_upscale)
}

/// The ratio one recorded upscale asks for: the scene's width over the
/// display's (`render[0] / output[0]`, so a 2/3 render scale is 2/3, not
/// 1.5). `None` for an empty side.
fn ratio_from_last_upscale(
    last: (&'static str, [u32; 2], [u32; 2], Option<char>),
) -> Option<f32> {
    let (_, render, output, _) = last;
    (render[0] > 0 && output[0] > 0).then(|| render[0] as f32 / output[0] as f32)
}

/// The offset `mode` asks for at `ratio` (the scene's width over the
/// display's; `None`: no upscaler). Always finite.
fn bias_offset(mode: Mode, ratio: Option<f32>) -> f32 {
    let log = ratio.filter(|r| r.is_finite() && *r > 0.0).map(f32::log2);
    let v = match mode {
        Mode::Off => 0.0,
        Mode::Auto => log.map_or(0.0, |l| l - 1.0),
        Mode::Offset(v) => v,
    };
    if v.is_finite() {
        v.clamp(-MAX_OFFSET, MAX_OFFSET)
    } else {
        0.0
    }
}

/// Whether `desc` is one of the kinds the bias is kept off.
fn kept(desc: &D3D12_SAMPLER_DESC) -> bool {
    let filter = desc.Filter.0 as u32;
    // D3D12's reduction field (bits 7-8): 0 filtering, 1 comparison,
    // 2 minimum, 3 maximum.
    let reduction = (filter >> 7) & 3;
    reduction != 0
        || desc.ComparisonFunc != D3D12_COMPARISON_FUNC_NEVER
        || desc.MinLOD >= desc.MaxLOD
        // Not anisotropic, and neither magnification nor minification
        // linear: a point sampler.
        || (filter & 0x40 == 0 && filter & 0x14 == 0)
}

/// `desc` with `offset` added to its bias, or as it was for a kept kind or a
/// zero offset. The sum starts from the title's own bias and never leaves
/// D3D12's range, so never below `D3D12_MIP_LOD_BIAS_MIN`.
fn apply(mut desc: D3D12_SAMPLER_DESC, offset: f32) -> D3D12_SAMPLER_DESC {
    if offset == 0.0 || kept(&desc) {
        return desc;
    }
    let title = if desc.MipLODBias.is_nan() {
        0.0
    } else {
        desc.MipLODBias
    };
    desc.MipLODBias =
        (title + offset).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    desc
}

/// The title's sampler with `LVINUX_MIP_BIAS`'s offset on its bias; off (the
/// default) hands `desc` back as it came.
pub(crate) fn adjust(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    let mode = mode();
    if mode == Mode::Off {
        return desc;
    }
    let ratio = render_ratio();
    let offset = bias_offset(mode, ratio);
    let out = apply(desc, offset);
    static SAID: AtomicBool = AtomicBool::new(false);
    if out.MipLODBias.to_bits() != desc.MipLODBias.to_bits() && !SAID.swap(true, Ordering::Relaxed)
    {
        tracing::debug!(
            title_bias = desc.MipLODBias,
            bias = out.MipLODBias,
            offset,
            ratio = ?ratio,
            "textures: a sampler's level bias was moved ({SWITCH}; said once)"
        );
    }
    out
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
/// `aniso_point_mip`: as [`aniso_point_mip`] says. `LVINUX_MIP_BIAS`'s offset
/// is on the bias (see the switch's documentation above); off, the title's.
pub(crate) fn console(words: &[u32; 27], aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    let desc = Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: f(11),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host(aniso_point_mip);
    adjust(desc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_descriptions_decode() {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear magnification
        w[2] = 0; // point minification
        w[3] = 2; // linear mips
        w[6..9].copy_from_slice(&[3, 3, 3]);
        w[10] = 1000.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!(d.Filter.0, 0x5, "min point, mag and mip linear");
        assert_eq!(d.AddressW, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
        assert_eq!(d.MaxLOD, 1000.0);
        // A less-or-equal test makes a comparison sampler; never does not.
        w[16] = 4;
        assert_eq!(console(&w, true).Filter.0, 0x85);
        assert_eq!(
            console(&w, true).ComparisonFunc,
            D3D12_COMPARISON_FUNC_LESS_EQUAL
        );
        w[16] = 1;
        assert_eq!(console(&w, true).Filter.0, 0x5);
    }

    /// Anisotropic samplers keep their mip filter: point mips where the
    /// host has anisotropic point-mip filtering (as static samplers do),
    /// linear mips where it has not; comparison and min/max reduction
    /// stay.
    #[test]
    fn anisotropic_samplers_keep_point_mips_where_the_host_can() {
        let mut w = [0u32; 27];
        w[1] = 3; // anisotropic bilinear magnification
        w[2] = 3; // and minification
        w[13] = 8;
        for (mip, supported, filter) in [
            (1, true, 0x54),
            (1, false, 0x55),
            (2, true, 0x55),
            (2, false, 0x55),
            (0, true, 0x54),
        ] {
            w[3] = mip;
            let d = console(&w, supported);
            assert_eq!(
                d.Filter.0, filter,
                "mip filter {mip}, point-mip support {supported}"
            );
            assert_eq!(d.MaxAnisotropy, 8);
        }
        w[3] = 1;
        w[16] = 4; // less or equal: a comparison sampler
        assert_eq!(console(&w, true).Filter.0, 0xd4);
        assert_eq!(console(&w, false).Filter.0, 0xd5);
        w[16] = 0;
        w[5] = 2; // maximum reduction
        assert_eq!(console(&w, true).Filter.0, 0x1d4);
        assert_eq!(console(&w, false).Filter.0, 0x1d5);
        w[5] = 1; // minimum reduction
        assert_eq!(console(&w, true).Filter.0, 0x154);
        assert_eq!(console(&w, false).Filter.0, 0x155);
    }

    /// The host takes the anisotropic samplers it says it can filter: a
    /// point-mip one where it has the feature, made in a sampler heap of
    /// ours, leaves the device as it was. It says which it made (a run
    /// without a device says it was skipped).
    #[test]
    fn the_host_takes_its_anisotropic_samplers() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no host GPU here");
            return;
        };
        let supported = aniso_point_mip(&host.device);
        let mut w = [0u32; 27];
        (w[1], w[2], w[3], w[13]) = (3, 3, 1, 16);
        let desc = console(&w, supported);
        assert_eq!(desc.Filter.0, if supported { 0x54 } else { 0x55 });
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: plain creation; the slot is the heap's first.
        unsafe {
            let heap: ID3D12DescriptorHeap = host.device.CreateDescriptorHeap(&heap_desc).unwrap();
            host.device
                .CreateSampler(&desc, heap.GetCPUDescriptorHandleForHeapStart());
            assert!(
                host.device.GetDeviceRemovedReason().is_ok(),
                "point-mip support {supported}"
            );
        }
        eprintln!("made an anisotropic sampler, filter {:#x}", desc.Filter.0);
    }

    #[test]
    fn mip_none_clamps_to_min_lod_and_inverted_lod_range_clamps() {
        let mut w = [0u32; 27];
        w[3] = 0; // mip none
        w[9] = 3.0f32.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (3.0, 3.0));

        w[9] = f32::NAN.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, 0.0));

        w[9] = f32::INFINITY.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX));

        w[3] = 2; // linear mips
        w[9] = 4.0f32.to_bits();
        w[10] = 1.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (4.0, 4.0));

        w[9] = f32::NAN.to_bits();
        w[10] = f32::INFINITY.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, D3D12_FLOAT32_MAX));

        w[9] = 2.5f32.to_bits();
        w[10] = f32::NAN.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (2.5, 2.5));

        w[9] = f32::NEG_INFINITY.to_bits();
        w[10] = f32::NEG_INFINITY.to_bits();
        let d = console(&w, true);
        assert_eq!(
            (d.MinLOD, d.MaxLOD),
            (-D3D12_FLOAT32_MAX, -D3D12_FLOAT32_MAX)
        );
    }

    #[test]
    fn bias_address_and_comparison_stay_in_host_bounds() {
        let mut w = [0u32; 27];
        w[6..9].copy_from_slice(&[0, 6, 3]);
        w[11] = 24.0f32.to_bits();
        w[16] = 99;
        let d = console(&w, true);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_CLAMP; 3]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = (-24.0f32).to_bits();
        w[5] = 1; // minimum reduction
        w[16] = 4; // less-or-equal, ignored when reduction != 1
        let d = console(&w, true);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = f32::NAN.to_bits();
        w[5] = 0; // plain mode, reduction == 1 from compare == 4
        w[6..9].copy_from_slice(&[1, 4, 5]);
        w[16] = 4;
        let d = console(&w, true);
        assert_eq!(d.MipLODBias, 0.0);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [
                D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                D3D12_TEXTURE_ADDRESS_MODE_BORDER,
                D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
            ]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);
    }

    /// The title's description from console words, built without `console()`
    /// so a `LVINUX_MIP_BIAS` in the test environment cannot move the bias
    /// these tests start from.
    fn title(edit: impl FnOnce(&mut [u32; 27])) -> D3D12_SAMPLER_DESC {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear magnification
        w[2] = 1; // linear minification
        w[3] = 2; // linear mips
        w[10] = 1000.0f32.to_bits();
        edit(&mut w);
        let f = |i: usize| f32::from_bits(w[i]);
        Fields {
            mag: w[1],
            min: w[2],
            mip: w[3],
            mode: w[5],
            address: [w[6], w[7], w[8]],
            min_lod: f(9),
            max_lod: f(10),
            bias: f(11),
            anisotropy: w[13],
            compare: w[16],
            border: [f(17), f(18), f(19), f(20)],
        }
        .host(true)
    }

    /// The process-global scale state [`set_scale`] writes, saved and put
    /// back so a test starts and ends with what the run had (the harness
    /// shares one process, and [`render_ratio`]'s fallback depends on
    /// `SCALE_WRITTEN`).
    struct Scale(Option<f32>, bool);

    impl Scale {
        fn save() -> Self {
            let bits = RENDER_RATIO.load(Ordering::Relaxed);
            Self(
                (bits != 0).then(|| f32::from_bits(bits)),
                SCALE_WRITTEN.load(Ordering::Relaxed),
            )
        }
    }

    impl Drop for Scale {
        fn drop(&mut self) {
            RENDER_RATIO.store(self.0.map_or(0, f32::to_bits), Ordering::Relaxed);
            SCALE_WRITTEN.store(self.1, Ordering::Relaxed);
        }
    }

    /// Tests that write the scale state take this lock first, so their
    /// guards cannot interleave with another test's.
    static SCALE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn scale_state() -> (std::sync::MutexGuard<'static, ()>, Scale) {
        let lock = SCALE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        (lock, Scale::save())
    }

    /// [`TEST_MODE`] set for the scope.
    struct ForcedMode(Option<Mode>);

    impl ForcedMode {
        fn set(mode: Mode) -> Self {
            Self(TEST_MODE.with(|c| c.replace(Some(mode))))
        }
    }

    impl Drop for ForcedMode {
        fn drop(&mut self) {
            TEST_MODE.with(|c| c.set(self.0));
        }
    }

    #[test]
    fn the_mip_bias_switch_parses() {
        assert_eq!(parse(""), Mode::Off);
        assert_eq!(parse("nonsense"), Mode::Off);
        assert_eq!(parse("NaN"), Mode::Off);
        assert_eq!(parse("inf"), Mode::Off);
        assert_eq!(parse("0"), Mode::Off);
        assert_eq!(parse(" auto "), Mode::Auto);
        assert_eq!(parse("AUTO"), Mode::Auto);
        assert_eq!(parse("-1.5"), Mode::Offset(-1.5));
        assert_eq!(parse("0.5"), Mode::Offset(0.5));
        assert_eq!(parse("-99"), Mode::Offset(-MAX_OFFSET));
        assert_eq!(parse("99"), Mode::Offset(MAX_OFFSET));
    }

    /// `bias = title + log2(render/display) - 1` (the DLSS guide), and
    /// nothing without an upscaler or with an unusable ratio. The pinned
    /// values: `python3 -c "import math; print(math.log2(2/3)-1)"` is
    /// -1.584962500721156, at 720 to 1080.
    #[test]
    fn the_auto_offset_follows_the_dlss_guide() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
        assert_eq!(bias_offset(Mode::Auto, Some(1.0)), -1.0);
        assert_eq!(bias_offset(Mode::Auto, Some(2.0)), 0.0);
        assert!(close(bias_offset(Mode::Auto, Some(720.0 / 1080.0)), -1.584_962_5));
        assert!(close(bias_offset(Mode::Auto, Some(2.0 / 3.0)), -1.584_962_5));
        assert_eq!(bias_offset(Mode::Auto, None), 0.0);
        for ratio in [Some(0.0), Some(-1.0), Some(f32::NAN), Some(f32::INFINITY)] {
            assert_eq!(bias_offset(Mode::Auto, ratio), 0.0, "{ratio:?}");
        }
        assert_eq!(bias_offset(Mode::Off, Some(0.5)), 0.0);
    }

    /// A float is the offset asked for, used as it is (and needs no
    /// upscaler).
    #[test]
    fn a_float_override_is_used_verbatim() {
        assert_eq!(bias_offset(Mode::Offset(0.5), None), 0.5);
        let own = title(|w| w[11] = 0.25f32.to_bits());
        let out = apply(own, bias_offset(Mode::Offset(0.5), None));
        assert_eq!(out.MipLODBias, 0.75);
    }

    /// The offset adds to the title's own bias, and the sum is clamped to
    /// D3D12's range: the minimum is the floor, so a title bias already
    /// there stays.
    #[test]
    fn the_offset_adds_to_the_titles_bias_and_clamps() {
        let own = title(|w| w[11] = (-0.5f32).to_bits());
        let moved = apply(own, -1.5);
        assert_eq!(moved.MipLODBias, -2.0);
        // Everything else is as it was.
        let mut back = moved;
        back.MipLODBias = own.MipLODBias;
        assert_eq!(format!("{back:?}"), format!("{own:?}"));
        assert_eq!(apply(own, -100.0).MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(apply(own, 100.0).MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        let at_floor = title(|w| w[11] = D3D12_MIP_LOD_BIAS_MIN.to_bits());
        assert_eq!(apply(at_floor, -1.0).MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        // A description whose bias is NaN (not one `Fields::host` makes)
        // starts from 0.
        let nan = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: 1000.0,
            MipLODBias: f32::NAN,
            ..Default::default()
        };
        assert_eq!(apply(nan, -1.0).MipLODBias, -1.0);
    }

    /// Comparison, minimum/maximum reduction, flat LOD range and point
    /// samplers keep the title's bias; filtered ones move.
    #[test]
    fn the_kinds_kept_keep_the_titles_bias() {
        let bias = 0.25f32.to_bits();
        let kept = |desc: D3D12_SAMPLER_DESC| assert_eq!(apply(desc, -2.0).MipLODBias, 0.25);
        kept(title(|w| (w[11], w[16]) = (bias, 4))); // less-or-equal: comparison
        kept(title(|w| (w[11], w[5]) = (bias, 1))); // minimum reduction
        kept(title(|w| (w[11], w[5]) = (bias, 2))); // maximum reduction
        kept(title(|w| (w[11], w[3]) = (bias, 0))); // no mip filter: flat LOD
        kept(title(|w| (w[11], w[9], w[10]) = (bias, 3.0f32.to_bits(), 3.0f32.to_bits())));
        kept(title(|w| (w[11], w[1], w[2]) = (bias, 0, 0))); // point
        // Point magnification alone, or anisotropic, are filtered: biased.
        assert_eq!(
            apply(title(|w| (w[11], w[1], w[2]) = (bias, 0, 1)), -2.0).MipLODBias,
            -1.75
        );
        assert_eq!(
            apply(title(|w| (w[11], w[1], w[2], w[13]) = (bias, 3, 3, 8)), -2.0).MipLODBias,
            -1.75
        );
    }

    /// [`set_scale`] is the answer once it has run, including its `None`;
    /// unusable numbers are `None`.
    #[test]
    fn set_scale_is_the_answer_once_written() {
        let (_lock, _restore) = scale_state();
        set_scale(Some(0.5));
        assert_eq!(render_ratio(), Some(0.5));
        set_scale(Some(f32::NAN));
        assert_eq!(render_ratio(), None);
        set_scale(Some(-1.0));
        assert_eq!(render_ratio(), None);
        set_scale(Some(0.0));
        assert_eq!(render_ratio(), None);
        set_scale(None);
        assert_eq!(render_ratio(), None);
    }

    /// Off (the default) hands the description back as it came.
    #[test]
    fn unset_leaves_the_descriptor_alone() {
        if mode() != Mode::Off {
            return; // the environment sets it
        }
        let desc = title(|w| w[11] = (-0.75f32).to_bits());
        assert_eq!(format!("{:?}", adjust(desc)), format!("{desc:?}"));
    }

    /// The switch reaches the description `console()` hands the device: a
    /// parsed float moves the title's bias verbatim, and `auto` moves it by
    /// the guide's offset at the scale the upscaler reported (0.5 gives
    /// log2(0.5) - 1 = -2.0). A `console()` that returns the description
    /// before `adjust` fails here.
    #[test]
    fn console_hands_the_switch_its_bias() {
        let (_lock, _restore) = scale_state();
        let words = |bias: f32| {
            let mut w = [0u32; 27];
            w[1] = 1; // bilinear magnification
            w[2] = 1; // linear minification
            w[3] = 2; // linear mips: a filtered sampler, not a kept kind
            w[10] = 1000.0f32.to_bits();
            w[11] = bias.to_bits();
            w
        };
        {
            let _forced = ForcedMode::set(parse("0.5"));
            assert_eq!(console(&words(0.25), true).MipLODBias, 0.75);
        }
        {
            let _forced = ForcedMode::set(Mode::Auto);
            set_scale(Some(0.5));
            assert_eq!(console(&words(0.25), true).MipLODBias, -1.75);
        }
    }

    /// The recorded upscale gives the scene's width over the display's, so an
    /// upscaling run is below 1 and `auto`'s log is negative: 1280x720 into
    /// 1920x1080 is 2/3, not 1.5. Swapped bindings fail here.
    #[test]
    fn the_upscales_ratio_is_render_over_output() {
        let ratio = ratio_from_last_upscale(("dlss", [1280, 720], [1920, 1080], Some('d')))
            .expect("a non-empty size");
        assert!((ratio - 2.0 / 3.0).abs() < 1e-6, "{ratio}");
        assert!(ratio < 1.0, "an upscaling run is below 1");
        let over = ratio_from_last_upscale(("dlss", [3840, 2160], [1920, 1080], None)).unwrap();
        assert!(over > 1.0, "a downscaling run is above 1");
        assert_eq!(
            ratio_from_last_upscale(("dlss", [0, 0], [1920, 1080], None)),
            None
        );
        assert_eq!(
            ratio_from_last_upscale(("dlss", [1280, 720], [0, 0], None)),
            None
        );
    }
}
