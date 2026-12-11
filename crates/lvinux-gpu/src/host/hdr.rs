//! HDR10 output (`LVINUX_HDR=1`): the host display's luminance, asked of
//! `IDXGIOutput6` for the title's `XDisplayTryEnableHdrMode`, and the swap
//! chain's colour space.
//!
//! The title renders SDR unless its display query answers enabled (1), so
//! with this switch off [`display`] returns `None` before any DXGI call, the
//! HLE answers 2 as before, and [`apply`] asks nothing of the chain. With it
//! on, the display must be in HDR — DXGI's
//! `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`, or KWin's own calibration
//! below when DXGI reports SDR — or the run stays SDR: the title's planes are
//! only worth promoting when there is an HDR output to show them on.
//!
//! Ported from Darner (`host/hdr.rs`, GPL-3.0-or-later): the output pick
//! (first in HDR, else the first, across every adapter), the nits clamps and
//! overrides, and the `CheckColorSpaceSupport` gate before `SetColorSpace1`.
//! The paper white default is Tapin's 203 nits (BT.2408 graphics white);
//! LARP and Darner use 150. The plane word's pairing with the chain format
//! is [`crate::queue::swap_chain_color_space`], where it is testable without
//! a device.
//!
//! `LVINUX_HDR_METADATA` (on unless exactly `0`) writes the display's
//! calibration to the chain as `DXGI_HDR_METADATA_HDR10` once the chain has
//! accepted the HDR10 colour space ([`metadata`]): BT.2020's primaries and
//! D65, the mastering range, and the content light levels. vkd3d-proton
//! forwards the struct to `VK_EXT_hdr_metadata`, so KWin tone-maps from the
//! content's light levels rather than the panel's EDID alone; without the
//! call an HDR10 chain carries no content metadata and the compositor's
//! static mapping is all it has. A write happens at most once per accepted
//! colour-space change — not at all when the present skips the ask, nor when
//! the chain settles SDR without ever carrying HDR10 and owing no reset
//! clear — and a chain that leaves HDR10 for SDR is cleared with
//! `DXGI_HDR_METADATA_TYPE_NONE`. A chain whose buffers were made again is
//! asked again, and cleared if it settles SDR: vkd3d-proton recreates the
//! Vulkan swapchain with the last request's colour space and metadata, so a
//! resize can carry either across a leave from HDR10 ([`present`]).
//!
//! Wayland/KDE. Upstream Wine tags an app's Vulkan surface with KWin's
//! `windows_bt2100` image description once the app asks for an HDR colour
//! space, but does not report HDR display capability to Win32 apps
//! (`target/upstream-sweep-20261208/hdr-linux-stack.md` §2); DXVK's
//! `GetDesc1().ColorSpace` therefore says SDR while KWin presents HDR. KWin
//! records the truth per output in `kwinoutputconfig.json`, which under Wine
//! maps to `%USERPROFILE%\.config\kwinoutputconfig.json`: its
//! `"highDynamicRange": true` is evidence the output is in HDR, and its
//! `sdrBrightness`/`maxPeakBrightnessOverride` are the user's calibrated
//! nits — what the operator's mpv setup goes by. The environment still beats
//! all of it. A selected KWin output is authoritative
//! (`LVINUX_HDR_KDE_FIRST`, on unless `0`): DXGI's output is chosen
//! independently (the first in HDR, across every adapter) and may be another
//! panel, so its `min`, peak and full-frame values are not mixed into KWin's
//! calibration. With no KWin output, DXGI describes the display and fills
//! what it reports. MaxFALL is written only when a source names a full-frame
//! peak (`LVINUX_HDR_MAXFALL_UNKNOWN`, on unless `0`); otherwise the field
//! is 0, unknown, rather than claiming the panel peak as every frame's
//! average.
//! `CheckColorSpaceSupport`'s PRESENT flag remains the real gate on the
//! chain: evidence that the display is in HDR does not make a chain able to
//! present it.

use std::mem::size_of;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE_HDR10,
    DXGI_HDR_METADATA_TYPE_NONE, DXGI_OUTPUT_DESC1, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT,
    IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::Interface;

/// The display's luminance range in nits: `min`, peak `max`, and the peak a
/// full frame may hold (`max_full_frame`), with whether a source named that
/// last value.
#[derive(Clone, Copy)]
pub(super) struct Display {
    pub(super) min: f32,
    pub(super) max: f32,
    pub(super) full: f32,
    /// Whether a source named the full-frame peak. When false, `full` only
    /// fills the title's `[min, max, full]` answer
    /// ([`crate::host::hdr_display`]) with the panel peak, and [`metadata`]
    /// writes MaxFALL as 0 — the field's no-claim value — rather than
    /// claiming that every frame averages the panel's peak.
    pub(super) full_known: bool,
}

impl Display {
    /// The full-frame peak HDR10 metadata may claim: only when a source
    /// named one, and never above the panel peak.
    fn full_frame(self) -> Option<f32> {
        self.full_known.then_some(self.full.min(self.max))
    }
}

/// Whether HDR output was opted in with `LVINUX_HDR=1` (off by default, so an
/// SDR run behaves as before).
pub(super) fn enabled() -> bool {
    crate::asked_for!("LVINUX_HDR")
}

/// A number from the environment, if it is one.
fn environment(name: &str) -> Option<f32> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

/// One output of KWin's `kwinoutputconfig.json`: the connector and the
/// calibration KDE stores for it. `sdrBrightness` is the SDR interface's
/// paper white on that output (BT.2408 graphics white, user-set);
/// `maxPeakBrightnessOverride` is the panel's peak as the user calibrated it
/// (the EDID value is what KWin reports under it).
#[derive(Clone, Debug, PartialEq)]
struct KdeOutput {
    connector: String,
    hdr: bool,
    sdr_brightness: Option<f32>,
    max_peak_override: Option<f32>,
}

/// The display's luminance range and paper white, with where each came from
/// for the one log line that says how the display was read.
#[derive(Clone, Copy)]
struct Sources {
    paper: &'static str,
    min: &'static str,
    max: &'static str,
    full: &'static str,
}

/// What [`display`] and [`paper_white`] need from the display, read once.
struct Calibration {
    display: Display,
    paper: f32,
    sources: Sources,
    /// DXGI's own claim (`GetDesc1().ColorSpace`).
    dxgi_hdr: bool,
    /// KWin's claim for the selected output (`"highDynamicRange"`).
    kde_hdr: bool,
    /// The selected KDE output's name, when one was selected.
    connector: Option<String>,
    /// DXGI's colour space, for the SDR warning.
    color_space: Option<i32>,
}

/// The host display's luminance range when `LVINUX_HDR=1` and the display is
/// in HDR mode — by DXGI's report, or (Wayland/KDE, where upstream Wine
/// reports SDR) by KWin's config; `None` presents SDR. Read once: a switch of
/// the display's mode mid-run is not followed.
pub(super) fn display() -> Option<Display> {
    let calibration = calibration()?;
    evidence(calibration.dxgi_hdr, calibration.kde_hdr)?;
    Some(calibration.display)
}

/// Whether the display is in HDR: DXGI's colour space, KWin's config (the
/// Wayland case, where upstream Wine reports SDR to Win32 apps), both, or
/// neither.
fn evidence(dxgi_hdr: bool, kde_hdr: bool) -> Option<&'static str> {
    match (dxgi_hdr, kde_hdr) {
        (true, true) => Some("DXGI and KDE"),
        (true, false) => Some("DXGI"),
        (false, true) => Some("KDE"),
        (false, false) => None,
    }
}

/// The display's calibration, read once. `None` with `LVINUX_HDR` off, before
/// any DXGI call or file read.
fn calibration() -> Option<&'static Calibration> {
    static CALIBRATION: OnceLock<Option<Calibration>> = OnceLock::new();
    CALIBRATION
        .get_or_init(|| {
            if !enabled() {
                return None;
            }
            let desc = output_desc();
            if let Some(desc) = &desc {
                tracing::info!(
                    color_space = desc.ColorSpace.0,
                    min_nits = desc.MinLuminance,
                    max_nits = desc.MaxLuminance,
                    max_full_nits = desc.MaxFullFrameLuminance,
                    "HDR display queried: the output's colour space and luminance"
                );
            }
            let kde = kde_output();
            let calibration = calibrate(desc.as_ref(), kde.as_ref(), environment);
            match evidence(calibration.dxgi_hdr, calibration.kde_hdr) {
                Some(evidence) => {
                    let Display { min, max, full, full_known } = calibration.display;
                    tracing::info!(
                        evidence,
                        connector = calibration.connector.as_deref().unwrap_or("none"),
                        paper_white = calibration.paper,
                        paper_from = calibration.sources.paper,
                        min_nits = min,
                        min_from = calibration.sources.min,
                        max_nits = max,
                        max_from = calibration.sources.max,
                        max_full_nits = ?full_known.then_some(full),
                        max_full_from = calibration.sources.full,
                        "HDR display: its luminance range in nits and where each value came from"
                    );
                }
                None => match calibration.color_space {
                    Some(color_space) => tracing::warn!(
                        color_space,
                        "HDR: the display is not in HDR mode and the KDE config names no HDR output; presenting SDR"
                    ),
                    None => tracing::warn!(
                        "HDR: no DXGI output could be queried and the KDE config names no HDR output; presenting SDR"
                    ),
                },
            }
            Some(calibration)
        })
        .as_ref()
}

/// The SDR interface's paper white in nits on an HDR10 output, read once:
/// `LVINUX_HDR_PAPER_WHITE` (80..=500), else KWin's `sdrBrightness` for the
/// output, else 203 (BT.2408's graphics white; LARP and Darner use 150,
/// Tapin 203).
pub(crate) fn paper_white() -> f32 {
    calibration().map_or_else(
        || environment("LVINUX_HDR_PAPER_WHITE").map_or(203.0, |v| v.clamp(80.0, 500.0)),
        |calibration| calibration.paper,
    )
}

/// One run's merge policy, so the pure merge can be tested in both
/// directions without touching the process environment.
#[derive(Clone, Copy)]
struct Merge {
    /// KWin named the output's calibration (`LVINUX_HDR_KDE_FIRST`, on
    /// unless `0`): its values are authoritative, and DXGI's report fills
    /// nothing — [`output_desc`] picks the first DXGI output in HDR and
    /// KDE's [`select`] picks its own, so the two need not be the same
    /// panel, and mixing their `min`, peak and `full` values would claim one
    /// panel's floor, peak and full-frame peak for another's calibration.
    kde_first: bool,
    /// No source named a full-frame peak (`LVINUX_HDR_MAXFALL_UNKNOWN`, on
    /// unless `0`): carry `full_known = false` so [`metadata`] writes
    /// MaxFALL as 0 (unknown) rather than claiming the panel peak as every
    /// frame's average.
    unknown_maxfall: bool,
}

/// The production merge: both switches read once, as every switch is.
fn calibrate(
    desc: Option<&DXGI_OUTPUT_DESC1>,
    kde: Option<&KdeOutput>,
    asked: impl Fn(&str) -> Option<f32>,
) -> Calibration {
    calibrate_with(
        desc,
        kde,
        asked,
        Merge {
            kde_first: crate::toggled!("LVINUX_HDR_KDE_FIRST"),
            unknown_maxfall: crate::toggled!("LVINUX_HDR_MAXFALL_UNKNOWN"),
        },
    )
}

/// Merges the display's range and paper white from the environment, KWin's
/// config and DXGI's own report — in that order of precedence — clamped as
/// before. KDE's calibration beats DXGI's guess because it is the user's,
/// measured (`kscreen-doctor` reports the same 260/654/344 this rig's config
/// holds). With [`Merge::kde_first`], a selected KWin output makes its
/// calibration authoritative: DXGI, whose output may be another panel, then
/// fills only the HDR evidence, not `min`, `max` or `full`.
fn calibrate_with(
    desc: Option<&DXGI_OUTPUT_DESC1>,
    kde: Option<&KdeOutput>,
    asked: impl Fn(&str) -> Option<f32>,
    merge: Merge,
) -> Calibration {
    let dxgi = |read: fn(&DXGI_OUTPUT_DESC1) -> f32| desc.map_or(0.0, read);
    // Whether DXGI's report describes the output being calibrated: it does
    // when KWin named none, or when the old mixing was asked for.
    let dxgi_fills = !(merge.kde_first && kde.is_some_and(|k| k.hdr));
    let (paper, paper_from) = match asked("LVINUX_HDR_PAPER_WHITE") {
        Some(v) => (v.clamp(80.0, 500.0), "environment"),
        None => match kde.and_then(|k| k.sdr_brightness) {
            Some(v) => (v.clamp(80.0, 500.0), "KDE"),
            None => (203.0, "default"),
        },
    };
    let (min, min_from) = match asked("LVINUX_HDR_MIN_NITS") {
        Some(v) => (v.clamp(0.001, 1.0), "environment"),
        None if !dxgi_fills => (0.001, "default"),
        None => {
            let v = dxgi(|d| d.MinLuminance);
            if v > 0.0 && v.is_finite() {
                (v, "DXGI")
            } else {
                (0.001, "default")
            }
        }
    };
    let (max, max_from) = match asked("LVINUX_HDR_MAX_NITS") {
        Some(v) => (v.clamp(200.0, 10_000.0), "environment"),
        None => match kde.and_then(|k| k.max_peak_override) {
            Some(v) => (v.clamp(200.0, 10_000.0), "KDE"),
            // KWin can omit the override, or store 0 for "none" (`positive`
            // maps both to `None`). With a KWin output selected, DXGI's peak
            // describes the independent pick's panel, not this one, so it
            // fills nothing here either — the same guard as `min` and
            // `full`. The neutral default is what an absent DXGI peak got.
            None if !dxgi_fills => (1000.0, "default"),
            None => {
                let v = dxgi(|d| d.MaxLuminance);
                if v > 100.0 && v.is_finite() {
                    (v, "DXGI")
                } else {
                    (1000.0, "default")
                }
            }
        },
    };
    // No source named a full-frame peak: the pre-fix merge claimed the
    // panel peak (and labelled it with the peak's own source, usually
    // "KDE"); the honest merge keeps the peak only for the title's answer
    // triple and marks it unknown for HDR10's MaxFALL.
    let peak = || {
        if merge.unknown_maxfall {
            (max, false, "unknown")
        } else {
            (max, true, max_from)
        }
    };
    let (full, full_known, full_from) = match asked("LVINUX_HDR_FULL_NITS") {
        Some(v) => (v.clamp(100.0, 10_000.0), true, "environment"),
        None if !dxgi_fills => peak(),
        None => {
            let v = dxgi(|d| d.MaxFullFrameLuminance);
            if v > 100.0 && v.is_finite() {
                (v, true, "DXGI")
            } else {
                peak()
            }
        }
    };
    Calibration {
        display: Display { min, max, full: full.min(max), full_known },
        paper,
        sources: Sources { paper: paper_from, min: min_from, max: max_from, full: full_from },
        dxgi_hdr: desc.is_some_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020),
        kde_hdr: kde.is_some_and(|k| k.hdr),
        connector: kde.map(|k| k.connector.clone()),
        color_space: desc.map(|d| d.ColorSpace.0),
    }
}

/// The display to go by: the first output (of any card) in HDR, else the
/// first. Only card 0's first output was ever asked in Darner before its
/// `pick_output`, so a second monitor in HDR, or a monitor on the CPU's
/// graphics, left HDR off.
fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    let mut all = Vec::new();
    // SAFETY: DXGI calls on interfaces this call makes and owns; every
    // enumeration ends at the first error (`DXGI_ERROR_NOT_FOUND`).
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else { break };
                if let Ok(output6) = output.cast::<IDXGIOutput6>()
                    && let Ok(desc) = output6.GetDesc1()
                {
                    all.push(desc);
                }
            }
        }
    }
    let hdr: Vec<bool> = all
        .iter()
        .map(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
        .collect();
    Some(all[pick(&hdr)?])
}

/// Which output to go by: the first in HDR, else the first; none for an
/// empty list.
fn pick(hdr: &[bool]) -> Option<usize> {
    hdr.iter().position(|&on| on).or((!hdr.is_empty()).then_some(0))
}

/// KWin's per-output calibration for the output to go by: `LVINUX_HDR_OUTPUT`
/// names the connector (e.g. `DP-3`), else the first output in HDR. The file
/// is `LVINUX_HDR_KDE_CONFIG` when set, else
/// `%USERPROFILE%\.config\kwinoutputconfig.json` (under Wine the Linux home).
/// Read once; absent or malformed is not an error — DXGI's report is used.
fn kde_output() -> Option<KdeOutput> {
    static KDE: OnceLock<Option<KdeOutput>> = OnceLock::new();
    KDE.get_or_init(|| {
        let path = kde_config_path()?;
        let text = std::fs::read_to_string(&path).ok()?;
        let Some(document) = parse(&text) else {
            tracing::debug!(path = %path.display(), "the KDE output config is not JSON; the display's own values are used");
            return None;
        };
        let wanted = std::env::var("LVINUX_HDR_OUTPUT").ok().filter(|name| !name.trim().is_empty());
        let selected = select(&outputs(&document), wanted.as_deref()).cloned();
        if let Some(output) = &selected {
            tracing::debug!(
                path = %path.display(),
                connector = %output.connector,
                hdr = output.hdr,
                sdr_brightness = ?output.sdr_brightness,
                max_peak_override = ?output.max_peak_override,
                "KDE output calibration read"
            );
        }
        selected
    })
    .clone()
}

/// Where KWin's config is: `LVINUX_HDR_KDE_CONFIG`, else `%USERPROFILE%`'s.
fn kde_config_path() -> Option<PathBuf> {
    std::env::var_os("LVINUX_HDR_KDE_CONFIG").map(PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE")
            .map(|home| PathBuf::from(home).join(".config").join("kwinoutputconfig.json"))
    })
}

/// The KDE output to go by: the one `LVINUX_HDR_OUTPUT` names, when that
/// output is in HDR (another panel's calibration is not used in its place);
/// with no name, the first output in HDR. An output whose
/// `"highDynamicRange"` is false is never selected, named or not.
fn select<'a>(outputs: &'a [KdeOutput], wanted: Option<&str>) -> Option<&'a KdeOutput> {
    match wanted {
        Some(name) => outputs.iter().find(|output| output.hdr && output.connector == name),
        None => outputs.iter().find(|output| output.hdr),
    }
}

// --- KWin's config, read without a JSON crate -----------------------------
//
// `kwinoutputconfig.json` is a local config file, not title data: a small
// recursive-descent reader that keeps only what the merge above needs is
// enough, and keeps the crate dependency-free.

/// The subset of JSON KWin's file uses.
#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    /// The member `key` of an object.
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(members) => members.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }

    /// The text of a string value.
    fn text(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The value of a boolean.
    fn truth(&self) -> Option<bool> {
        match self {
            Json::Bool(truth) => Some(*truth),
            _ => None,
        }
    }

    /// A number that a luminance may be: finite and above zero (KWin writes
    /// no "unset" marker; a zero override means none).
    fn positive(&self) -> Option<f32> {
        match self {
            Json::Number(number) if number.is_finite() && *number > 0.0 => Some(*number as f32),
            _ => None,
        }
    }
}

/// Parses `text` as JSON: `None` for anything malformed.
fn parse(text: &str) -> Option<Json> {
    let bytes = text.as_bytes();
    let mut at = 0;
    let value = value(bytes, &mut at, 0)?;
    skip(bytes, &mut at);
    (at == bytes.len()).then_some(value)
}

/// How deep a value may nest: KWin's file nests four levels.
const MOST_DEPTH: u32 = 64;

/// Parses the value at `at`.
fn value(bytes: &[u8], at: &mut usize, depth: u32) -> Option<Json> {
    if depth > MOST_DEPTH {
        return None;
    }
    skip(bytes, at);
    match *bytes.get(*at)? {
        b'{' => object(bytes, at, depth),
        b'[' => array(bytes, at, depth),
        b'"' => string(bytes, at).map(Json::Text),
        b't' => literal(bytes, at, b"true").then_some(Json::Bool(true)),
        b'f' => literal(bytes, at, b"false").then_some(Json::Bool(false)),
        b'n' => literal(bytes, at, b"null").then_some(Json::Null),
        b'-' | b'0'..=b'9' => number(bytes, at),
        _ => None,
    }
}

/// Skips JSON whitespace.
fn skip(bytes: &[u8], at: &mut usize) {
    while let Some(&byte) = bytes.get(*at) {
        if !matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            break;
        }
        *at += 1;
    }
}

/// Parses an object (`at` is on its `{`).
fn object(bytes: &[u8], at: &mut usize, depth: u32) -> Option<Json> {
    *at += 1;
    let mut members = Vec::new();
    skip(bytes, at);
    if bytes.get(*at) == Some(&b'}') {
        *at += 1;
        return Some(Json::Object(members));
    }
    loop {
        skip(bytes, at);
        let key = string(bytes, at)?;
        skip(bytes, at);
        if bytes.get(*at) != Some(&b':') {
            return None;
        }
        *at += 1;
        members.push((key, value(bytes, at, depth + 1)?));
        skip(bytes, at);
        match bytes.get(*at) {
            Some(&b',') => *at += 1,
            Some(&b'}') => {
                *at += 1;
                return Some(Json::Object(members));
            }
            _ => return None,
        }
    }
}

/// Parses an array (`at` is on its `[`).
fn array(bytes: &[u8], at: &mut usize, depth: u32) -> Option<Json> {
    *at += 1;
    let mut items = Vec::new();
    skip(bytes, at);
    if bytes.get(*at) == Some(&b']') {
        *at += 1;
        return Some(Json::Array(items));
    }
    loop {
        items.push(value(bytes, at, depth + 1)?);
        skip(bytes, at);
        match bytes.get(*at) {
            Some(&b',') => *at += 1,
            Some(&b']') => {
                *at += 1;
                return Some(Json::Array(items));
            }
            _ => return None,
        }
    }
}

/// Parses a string (`at` is on its opening quote), escapes included.
fn string(bytes: &[u8], at: &mut usize) -> Option<String> {
    if bytes.get(*at) != Some(&b'"') {
        return None;
    }
    *at += 1;
    let mut text = String::new();
    loop {
        match *bytes.get(*at)? {
            b'"' => {
                *at += 1;
                return Some(text);
            }
            b'\\' => {
                *at += 1;
                let escaped = *bytes.get(*at)?;
                *at += 1;
                let character = match escaped {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'u' => {
                        let mut code = 0;
                        for _ in 0..4 {
                            code = code * 16 + hex(*bytes.get(*at)?)?;
                            *at += 1;
                        }
                        char::from_u32(code)?
                    }
                    _ => return None,
                };
                text.push(character);
            }
            _ => {
                // A UTF-8 scalar (the input is a `&str`, so the tail is valid
                // from every boundary this walk lands on).
                let character = std::str::from_utf8(&bytes[*at..]).ok()?.chars().next()?;
                text.push(character);
                *at += character.len_utf8();
            }
        }
    }
}

/// One hex digit of a `\u` escape.
fn hex(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some(u32::from(byte - b'0')),
        b'a'..=b'f' => Some(u32::from(byte - b'a') + 10),
        b'A'..=b'F' => Some(u32::from(byte - b'A') + 10),
        _ => None,
    }
}

/// Parses a number: JSON's grammar, permissively (`f64`'s parser accepts what
/// JSON would not write: leading zeros, a trailing `.`, and over-range
/// exponents, which become `inf`).
fn number(bytes: &[u8], at: &mut usize) -> Option<Json> {
    let start = *at;
    while let Some(&byte) = bytes.get(*at) {
        if !byte.is_ascii_digit() && !matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
            break;
        }
        *at += 1;
    }
    std::str::from_utf8(&bytes[start..*at]).ok()?.parse().ok().map(Json::Number)
}

/// Consumes `word` at `at` (an unquoted literal).
fn literal(bytes: &[u8], at: &mut usize, word: &[u8]) -> bool {
    let there = bytes.len() - *at >= word.len() && &bytes[*at..*at + word.len()] == word;
    if there {
        *at += word.len();
    }
    there
}

/// Every output KWin's config records, in file order: an object with a
/// `connectorName` and a `highDynamicRange`. The file's other blocks
/// (`setups`, each output's `mode`) hold neither at the same level.
fn outputs(document: &Json) -> Vec<KdeOutput> {
    fn walk(value: &Json, found: &mut Vec<KdeOutput>) {
        match value {
            Json::Array(items) => items.iter().for_each(|item| walk(item, found)),
            Json::Object(members) => {
                if let (Some(connector), Some(hdr)) = (
                    value.get("connectorName").and_then(Json::text),
                    value.get("highDynamicRange").and_then(Json::truth),
                ) {
                    found.push(KdeOutput {
                        connector: connector.to_owned(),
                        hdr,
                        sdr_brightness: value.get("sdrBrightness").and_then(Json::positive),
                        max_peak_override: value.get("maxPeakBrightnessOverride").and_then(Json::positive),
                    });
                }
                for (_, member) in members {
                    walk(member, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(document, &mut found);
    found
}

/// What one present settles the chain to: the space to record and whether
/// the frame is HDR10. Pure (the two DXGI calls happen in [`present`]):
/// `wanted` is the space the frame's format asks for, `checked` whether
/// `CheckColorSpaceSupport` reported it presentable, `accepted` whether
/// `SetColorSpace1` took the space then asked (the SDR space when the check
/// said no), and `current` what the chain was in before this present.
///
/// A refused set leaves `current` in place: the refused space is never
/// recorded, so the early return in [`present`] cannot report HDR10 over a
/// chain that stayed SDR, and a later present asks again. Recording the
/// refused space instead would leave HDR10 "presenting" on an SDR chain for
/// the rest of the run (the composer, FSR's transfer function and the
/// screenshot's tone map all follow it).
const fn settled(
    wanted: DXGI_COLOR_SPACE_TYPE,
    checked: bool,
    accepted: bool,
    current: Option<DXGI_COLOR_SPACE_TYPE>,
) -> (Option<DXGI_COLOR_SPACE_TYPE>, bool) {
    if !accepted {
        return (current, space_is_hdr10(current));
    }
    let asked = DXGI_COLOR_SPACE_TYPE(if checked {
        wanted.0
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709.0
    });
    let recorded = Some(asked);
    (recorded, space_is_hdr10(recorded))
}

/// Whether `space` is the HDR10 space (PQ / BT.2020): a `const fn` so the
/// decision above is also checked by `cargo xwin check --all-targets` on a
/// host with no Windows to run the tests on.
const fn space_is_hdr10(space: Option<DXGI_COLOR_SPACE_TYPE>) -> bool {
    match space {
        Some(space) => space.0 == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0,
        None => false,
    }
}

/// The swap chain the last present asked, by raw pointer: a chain seen here
/// before is not a fresh one, so a `None` recorded space on it came from the
/// resize reset rather than from a chain never told a space.
static LAST_CHAIN: AtomicIsize = AtomicIsize::new(0);

/// Whether a cleared recorded space means the chain's buffers were made
/// again: only on a chain that was served before. A fresh chain's `None` is
/// "nothing asked yet", not a reset. Pure, so the distinction is tested
/// without a device; [`chain_was_reset`] supplies `served` from the pointer.
const fn is_reset(current: Option<DXGI_COLOR_SPACE_TYPE>, served: bool) -> bool {
    current.is_none() && served
}

/// Whether `raw` is the chain the last call saw, recording it as the last: a
/// pointer seen here before is not fresh. Split from [`chain_was_reset`] so
/// the bookkeeping is tested on synthetic pointers, without a device.
fn seen_before(last: &AtomicIsize, raw: isize) -> bool {
    last.swap(raw, Ordering::Relaxed) == raw
}

/// Whether this chain's buffers were made again since the host last
/// recorded its colour space: `host` sets `color_space` to `None` after a
/// successful `ResizeBuffers`, and vkd3d-proton recreates the Vulkan
/// swapchain in the last request's colour space, so the cleared record does
/// not mean DXGI's default. A fresh chain — a pointer not seen before — is
/// still skipped as the default; a reset one must be asked.
fn chain_was_reset(swap_chain: &IDXGISwapChain3, current: Option<DXGI_COLOR_SPACE_TYPE>) -> bool {
    is_reset(current, seen_before(&LAST_CHAIN, swap_chain.as_raw() as isize))
}

/// Whether the chain may carry HDR10 metadata from before its buffers were
/// made again: vkd3d-proton recreates the Vulkan swapchain with the last
/// request's `dxgi_hdr_metadata`, so a leave from HDR10 that also resets the
/// chain would otherwise keep the old mastering and light levels live on an
/// SDR chain. Set when [`chain_was_reset`] reports a reset, and consumed by
/// the next accepted settle's successful [`metadata_write`] call alone.
static METADATA_PENDING_CLEAR: AtomicBool = AtomicBool::new(false);

/// Whether a chain the host has not told a space yet is already in `wanted`
/// by DXGI's default. That is G22 / BT.709 on a new flip-model chain of
/// every format but `R16G16B16A16_FLOAT`, whose chains are in scRGB
/// (G10 / BT.709) until told (DXGI's `DXGI_COLOR_SPACE_TYPE` notes). An SDR
/// word on an FP16 chain must therefore be asked for ([`present`]):
/// skipping the ask, as the early return here used to, left the chain in
/// scRGB and scanned the gamma-2.2 frame out as linear light while the host
/// recorded SDR.
///
/// `reset` marks a chain whose recorded space a `ResizeBuffers` cleared
/// ([`chain_was_reset`]): its buffers were made again and vkd3d-proton
/// recreates the Vulkan swapchain with the last request's colour space, so
/// DXGI's default cannot be assumed and the ask must be made — an SDR word
/// on an 8-bit chain after a leave from HDR10 is otherwise recorded SDR but
/// scanned out as the PQ the recreated chain kept.
const fn is_chain_default(
    wanted: DXGI_COLOR_SPACE_TYPE,
    format: DXGI_FORMAT,
    current: Option<DXGI_COLOR_SPACE_TYPE>,
    reset: bool,
) -> bool {
    current.is_none()
        && !reset
        && wanted.0 == DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709.0
        && format.0 != DXGI_FORMAT_R16G16B16A16_FLOAT.0
}

/// Asks the swap chain for the colour space its format and the base plane's
/// word pair to ([`crate::queue::swap_chain_color_space`]), after
/// `CheckColorSpaceSupport` says the chain can present it; returns whether the
/// frame is HDR10 (PQ / BT.2020) on the chain now. `current` is what the chain
/// was last told, so a repeat is skipped, and what it records is what the
/// chain answered — the refused space is never taken for the chain's state.
/// With `LVINUX_HDR` off nothing is asked of DXGI at all.
pub(super) fn apply(
    swap_chain: &IDXGISwapChain3,
    current: &mut Option<DXGI_COLOR_SPACE_TYPE>,
    format: DXGI_FORMAT,
    plane_space: Option<u32>,
) -> bool {
    let (space, hdr10) = present(swap_chain, *current, format, plane_space);
    *current = space;
    hdr10
}

/// One present's colour-space work: the space the chain is in after it and
/// whether the frame is HDR10. `current` is what the chain was last told.
fn present(
    swap_chain: &IDXGISwapChain3,
    current: Option<DXGI_COLOR_SPACE_TYPE>,
    format: DXGI_FORMAT,
    plane_space: Option<u32>,
) -> (Option<DXGI_COLOR_SPACE_TYPE>, bool) {
    if !enabled() {
        return (current, false);
    }
    let sdr = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    let wanted = DXGI_COLOR_SPACE_TYPE(crate::queue::swap_chain_color_space(format.0 as u32, plane_space) as i32);
    if plane_space.is_some_and(|space| space != 0) && wanted == sdr {
        warn_once(&MISMATCH, || {
            tracing::warn!(
                format = format.0,
                ?plane_space,
                "HDR: the base plane's colour space does not pair with the swap chain's format; presenting SDR"
            );
        });
    }
    // A chain whose buffers were made again is not at DXGI's default: the
    // resize reset the recorded space, but vkd3d-proton recreated the
    // Vulkan swapchain with the last request's colour space, and the
    // metadata it stored came along. The ask must be made, and the metadata
    // cleared on the next accepted settle.
    let reset = chain_was_reset(swap_chain, current);
    if reset {
        METADATA_PENDING_CLEAR.store(true, Ordering::Relaxed);
    }
    if current == Some(wanted) {
        return (Some(wanted), space_is_hdr10(Some(wanted)));
    }
    // The chain's own default: nothing need be asked the first time an SDR
    // frame is presented — unless the chain is FP16, whose default is
    // scRGB, or a resize has left the chain's actual state unknown.
    if is_chain_default(wanted, format, current, reset) {
        return (Some(wanted), false);
    }
    // SAFETY: our live swap chain.
    let checked = unsafe { swap_chain.CheckColorSpaceSupport(wanted) }
        .is_ok_and(|flags| flags & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 != 0);
    let asked = if checked {
        wanted
    } else {
        warn_once(&UNSUPPORTED, || {
            tracing::warn!(
                wanted = wanted.0,
                format = format.0,
                "HDR: the swap chain cannot present that colour space; presenting SDR"
            );
        });
        sdr
    };
    // SAFETY: as above.
    let accepted = match unsafe { swap_chain.SetColorSpace1(asked) } {
        Ok(()) => true,
        Err(e) => {
            warn_once(&REFUSED, || {
                tracing::warn!(error = %e, color_space = asked.0, "HDR: the swap chain refused its colour space; presenting SDR");
            });
            false
        }
    };
    let answer = settled(wanted, checked, accepted, current);
    if accepted {
        tracing::info!(color_space = asked.0, format = format.0, hdr10 = answer.1, "swap chain colour space");
    }
    // One metadata write per accepted change: [`metadata_write`] answers
    // `Skip` unless a `SetColorSpace1` was made and took the space — the
    // repeat and chain-default early returns above never get here, so a run
    // of repeated presents writes nothing. A refused set is not a change
    // and writes nothing either, and the switch gates the call itself. The
    // clear a resize may owe is consumed by a successful call alone, never
    // before it: a failed call keeps the flag so the next accepted settle
    // retries it, and a refused ask leaves the chain, metadata included, as
    // it was for the next settle.
    let metadata_on = metadata_enabled();
    let pending_clear = METADATA_PENDING_CLEAR.load(Ordering::Relaxed);
    let write = metadata_write(
        accepted,
        metadata_on,
        answer.1,
        space_is_hdr10(current),
        pending_clear,
    );
    let wrote = match write {
        MetadataWrite::Hdr10 => {
            calibration().is_some_and(|calibration| write_hdr10_metadata(swap_chain, calibration.display))
        }
        MetadataWrite::Clear => clear_hdr10_metadata(swap_chain),
        MetadataWrite::Skip => false,
    };
    METADATA_PENDING_CLEAR.store(pending_clear_after(pending_clear, wrote), Ordering::Relaxed);
    answer
}

static MISMATCH: AtomicBool = AtomicBool::new(false);
static UNSUPPORTED: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Says `say` once per run, however many presents ask.
fn warn_once(seen: &AtomicBool, say: impl FnOnce()) {
    if !seen.swap(true, Ordering::Relaxed) {
        say();
    }
}

/// The metadata switch's variable, in one place so every reader — the
/// ordinary one and the diagnostics branch's `toggled!` — asks for the same
/// name. `toggled!` takes an expression, so it is handed this constant, not
/// a duplicated literal. The ordinary build's helpers (`switch_on`,
/// `metadata_switch`) are compiled out of a non-test diagnostics build, so
/// there this constant's only use is that argument: duplicating the literal
/// leaves it dead, which `-D warnings` refuses.
const METADATA_VARIABLE: &str = "LVINUX_HDR_METADATA";

/// The `toggled!` polarity as a function of the switch's value: on unless
/// the value is exactly `0`, and on when unset. Pure, so the polarity is
/// tested on values without touching the process environment. What the
/// tests that must move a variable rely on is the caching: `toggled!` (and
/// the ordinary reader below) keeps the first value it reads in a
/// `OnceLock`, so a later change to the variable is not seen. Built for the
/// ordinary reader and for tests; a diagnostics build reads the switch
/// through `toggled!` itself.
#[cfg(any(test, not(any(feature = "diagnostics", feature = "ab"))))]
fn switch_on(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

/// [`metadata_enabled`] through `read`: `read` is asked for
/// [`METADATA_VARIABLE`] and the answer is [`switch_on`]'s. Split out so a
/// test pins the variable's name and the polarity without touching the
/// process environment; the ordinary production reader calls it with
/// `std::env::var_os` and caches the answer, so the variable is read once.
/// Built for the ordinary reader and for tests, as [`switch_on`] is.
#[cfg(any(test, not(any(feature = "diagnostics", feature = "ab"))))]
fn metadata_switch(read: impl FnOnce(&str) -> Option<std::ffi::OsString>) -> bool {
    switch_on(read(METADATA_VARIABLE).as_deref())
}

/// Whether HDR10 metadata is written with the colour space
/// (`LVINUX_HDR_METADATA`, on unless exactly `0`). [`enabled`] gates the
/// whole path; this switch only the metadata call, so an HDR run can be
/// compared with and without it. Read once, as every switch in `switch.rs`
/// is: a diagnostics build reads it through `toggled!`, the authority,
/// which also follows a `LVINUX_AB` phase; the constant it is handed is
/// [`METADATA_VARIABLE`], whose value a test pins. An ordinary build
/// caches `metadata_read`'s answer in a `OnceLock`.
#[cfg(any(feature = "diagnostics", feature = "ab"))]
fn metadata_enabled() -> bool {
    crate::toggled!(METADATA_VARIABLE)
}

/// The ordinary build's uncached read of the metadata switch: the variable
/// [`metadata_switch`] names, through `std::env`. Split out of
/// [`metadata_enabled`]'s initializer so a test can exercise the production
/// body in both directions after the `OnceLock` has pinned the first one.
#[cfg(not(any(feature = "diagnostics", feature = "ab")))]
fn metadata_read() -> bool {
    metadata_switch(|name| std::env::var_os(name))
}

/// [`metadata_enabled`] without the diagnostics build's `LVINUX_AB` phase:
/// [`metadata_read`]'s answer, cached so the variable is read once.
#[cfg(not(any(feature = "diagnostics", feature = "ab")))]
fn metadata_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(metadata_read)
}

/// What an accepted colour-space change does with the chain's metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MetadataWrite {
    /// The chain settled to HDR10: write the calibration's metadata.
    Hdr10,
    /// The chain left the HDR10 it carried, or a resize may have left the
    /// metadata behind on a recreated chain: clear the stale metadata.
    Clear,
    /// Nothing was carried and nothing settled: no call.
    Skip,
}

/// What one present's colour-space settlement does with the chain's HDR10
/// metadata, as the one pure decision [`present`] consults. `accepted`
/// whether this present's `SetColorSpace1` was made and took its space — a
/// refused set is not a colour-space change; `enabled` the
/// `LVINUX_HDR_METADATA` switch; `settled_hdr10` whether the chain is HDR10
/// after this present; `was_hdr10` whether the chain carried HDR10 before
/// it; and `pending_clear` whether a successful `ResizeBuffers` has since
/// cleared the recorded space ([`chain_was_reset`]), in which case the
/// recreated chain may carry the last request's metadata even though
/// `was_hdr10` is false.
///
/// A settle to HDR10 writes fresh metadata, and `SetHDRMetaData` replaces
/// the chain's metadata wholesale, so the write subsumes a pending clear;
/// only a settle to SDR needs the explicit clear. The decision is made on
/// every present but answers `Skip` unless an accepted change reached it,
/// so repeated presents write and clear nothing.
fn metadata_write(
    accepted: bool,
    enabled: bool,
    settled_hdr10: bool,
    was_hdr10: bool,
    pending_clear: bool,
) -> MetadataWrite {
    if !accepted || !enabled {
        return MetadataWrite::Skip;
    }
    if settled_hdr10 {
        return MetadataWrite::Hdr10;
    }
    if was_hdr10 || pending_clear {
        MetadataWrite::Clear
    } else {
        MetadataWrite::Skip
    }
}

/// The pending clear after one present's metadata work: the flag records work
/// the chain still owes, so only a call that succeeded consumes it. A clear
/// that failed — or a `TYPE_NONE` the chain could not be asked for — keeps
/// it, and the next accepted settle retries; without that the stale metadata
/// stays live, because same-space presents early-return and never settle
/// again. A successful `HDR10` write also consumes it: `SetHDRMetaData`
/// replaces the chain's metadata wholesale.
const fn pending_clear_after(pending: bool, wrote: bool) -> bool {
    pending && !wrote
}

/// A chromaticity coordinate as HDR10's 1/50000 units, rounded to nearest
/// and clamped to `u16` (Rust's float-to-int cast saturates). `f64` holds
/// the standard's constants, and the rounding is load-bearing for the two
/// whose product lands just under a whole unit in binary: a truncating cast
/// reads 0.292 as 14599 and 0.3127 as 15634, one unit low each (measured;
/// the other six coordinates multiply to exact units).
fn chromaticity(coordinate: f64) -> u16 {
    (coordinate * 50_000.0).round().max(0.0) as u16
}

/// A luminance in nits as HDR10's 16-bit content-light fields: rounded to
/// nearest and clamped to 1..=65535, because a light level of 0 is read as
/// unknown. (`max` also maps NaN to 1; the cast saturates above the range.)
fn nits16(nits: f32) -> u16 {
    nits.round().max(1.0) as u16
}

/// A luminance in nits as `MaxMasteringLuminance`: whole nits, rounded to
/// nearest and never below 1 (0 would read as no mastering range).
fn nits32(nits: f32) -> u32 {
    nits.round().max(1.0) as u32
}

/// A luminance in nits as `MinMasteringLuminance`: 1/10000ths of a nit (the
/// header's unit; `MaxMasteringLuminance` is whole nits), rounded to nearest
/// and never below 1.
fn nits10000(nits: f32) -> u32 {
    (f64::from(nits) * 10_000.0).round().max(1.0) as u32
}

/// `display`'s calibration as the HDR10 metadata structure: BT.2020's
/// primaries and D65 white point in DXGI's 1/50000 units, the mastering
/// luminance (`max` in whole nits, `min` in 1/10000ths), and the content
/// light levels in nits. A calibration whose fields cross is pulled into
/// order — `min` never exceeds `max` and `full` never exceeds `max` — so the
/// struct stays valid HDR10 however the environment, KDE and DXGI values
/// combine. `MaxFrameAverageLightLevel` is 0 (the field's unknown value)
/// unless a source named a full-frame peak: writing the panel peak there
/// claims every frame averages the panel's maximum, and a compositor that
/// tone-maps on MaxFALL dims the whole run for it.
fn metadata(display: Display) -> DXGI_HDR_METADATA_HDR10 {
    let max = nits32(display.max);
    let min = nits10000(display.min).min(max.saturating_mul(10_000));
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: [chromaticity(0.708), chromaticity(0.292)],
        GreenPrimary: [chromaticity(0.170), chromaticity(0.797)],
        BluePrimary: [chromaticity(0.131), chromaticity(0.046)],
        WhitePoint: [chromaticity(0.3127), chromaticity(0.3290)],
        MaxMasteringLuminance: max,
        MinMasteringLuminance: min,
        MaxContentLightLevel: nits16(display.max),
        MaxFrameAverageLightLevel: display.full_frame().map_or(0, nits16),
    }
}

static METADATA_UNAVAILABLE: AtomicBool = AtomicBool::new(false);
static METADATA_REFUSED: AtomicBool = AtomicBool::new(false);

/// Writes `display`'s calibration to the chain as `DXGI_HDR_METADATA_HDR10`,
/// after the chain accepted the HDR10 colour space; answers whether the chain
/// took it. vkd3d-proton forwards the struct to `VK_EXT_hdr_metadata`, so KWin
/// tone-maps from the content's mastering range and light levels rather than
/// the panel's EDID alone. A chain without `IDXGISwapChain4`, or one whose
/// call fails, warns once and degrades: the colour space is already set and
/// the frame still presents.
fn write_hdr10_metadata(swap_chain: &IDXGISwapChain3, display: Display) -> bool {
    let chain: IDXGISwapChain4 = match swap_chain.cast() {
        Ok(chain) => chain,
        Err(e) => {
            warn_once(&METADATA_UNAVAILABLE, || {
                tracing::warn!(
                    error = %e,
                    "HDR: the swap chain has no IDXGISwapChain4; no HDR10 metadata is written"
                );
            });
            return false;
        }
    };
    let metadata = metadata(display);
    // SAFETY: `metadata` is a plain struct of integers and the slice spans
    // exactly its bytes; both live across the call.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(&metadata).cast::<u8>(),
            size_of::<DXGI_HDR_METADATA_HDR10>(),
        )
    };
    // SAFETY: our live swap chain, and a slice of the size `SetHDRMetaData`
    // requires for `DXGI_HDR_METADATA_TYPE_HDR10`.
    match unsafe { chain.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes)) } {
        Ok(()) => {
            tracing::info!(
                max_mastering_nits = metadata.MaxMasteringLuminance,
                min_mastering_units = metadata.MinMasteringLuminance,
                max_content_nits = metadata.MaxContentLightLevel,
                max_frame_average_nits = metadata.MaxFrameAverageLightLevel,
                "HDR10 metadata written to the swap chain"
            );
            true
        }
        Err(e) => {
            warn_once(&METADATA_REFUSED, || {
                tracing::warn!(
                    error = %e,
                    "HDR: the swap chain refused its HDR10 metadata; presenting with the colour space alone"
                );
            });
            false
        }
    }
}

/// Clears the chain's HDR10 metadata when it settles from HDR10 to SDR: the
/// compositor must not keep tone-mapping an SDR chain from the old content
/// light levels; answers whether the clear was made, so a failure stays owed.
/// Same degradation as [`write_hdr10_metadata`].
fn clear_hdr10_metadata(swap_chain: &IDXGISwapChain3) -> bool {
    let chain: IDXGISwapChain4 = match swap_chain.cast() {
        Ok(chain) => chain,
        Err(e) => {
            warn_once(&METADATA_UNAVAILABLE, || {
                tracing::warn!(
                    error = %e,
                    "HDR: the swap chain has no IDXGISwapChain4; its HDR10 metadata is not cleared"
                );
            });
            return false;
        }
    };
    // SAFETY: our live swap chain; `TYPE_NONE` carries no metadata, so no
    // pointer is passed.
    match unsafe { chain.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_NONE, None) } {
        Ok(()) => true,
        Err(e) => {
            warn_once(&METADATA_REFUSED, || {
                tracing::warn!(error = %e, "HDR: the swap chain refused to clear its HDR10 metadata");
            });
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `kwinoutputconfig.json` shaped like KWin's on this rig (2026-12-08):
    /// the `outputs` block holds the calibration (DP-3 and DP-1 are both in
    /// HDR here), the `setups` block only the arrangement, and each output
    /// nests its mode. The third output, an SDR one, is synthetic — the real
    /// file has no SDR output today — so the never-select case is tested.
    /// With both real outputs in HDR, unnamed selection is by file order
    /// (DP-3).
    const KWIN: &str = r#"[
        {
            "data": [
                {
                    "connectorName": "DP-3",
                    "edrPolicy": "always",
                    "highDynamicRange": true,
                    "hdrColorProfileSource": "EDID",
                    "maxPeakBrightnessOverride": 654,
                    "mode": { "cvt": { "clock": 655250, "hdisplay": 2560, "vdisplay": 1440 }, "flags": 0 },
                    "sdrBrightness": 260,
                    "uuid": "d7f03029-dd05-4776-b62d-dbe8c63e8e8f",
                    "wideColorGamut": true
                },
                {
                    "connectorName": "DP-1",
                    "highDynamicRange": true,
                    "maxPeakBrightnessOverride": 700,
                    "sdrBrightness": 253,
                    "uuid": "e5f4bed4-9793-4eca-8d58-c11ad47d11b4"
                },
                {
                    "connectorName": "HDMI-1",
                    "highDynamicRange": false,
                    "maxPeakBrightnessOverride": 400,
                    "sdrBrightness": 120,
                    "uuid": "00000000-0000-0000-0000-000000000000"
                }
            ],
            "name": "outputs"
        },
        {
            "data": [
                {
                    "lidClosed": false,
                    "outputs": [
                        { "enabled": true, "outputIndex": 0, "position": { "x": 0, "y": 0 }, "priority": 1 }
                    ]
                }
            ],
            "name": "setups"
        }
    ]"#;

    /// The display to go by is the first in HDR, else the first, and an empty
    /// list has none (Darner `pick_output`).
    #[test]
    fn an_hdr_output_is_picked_before_the_first() {
        assert_eq!(pick(&[false, true, true]), Some(1));
        assert_eq!(pick(&[false, false]), Some(0));
        assert_eq!(pick(&[]), None);
    }

    /// KWin's file parses into its outputs alone — the `setups` block and the
    /// nested mode are not outputs — with each output's calibration.
    #[test]
    fn the_kde_config_is_read_for_its_outputs_calibration() {
        let document = parse(KWIN).expect("the fixture is JSON");
        let found = outputs(&document);
        assert_eq!(found.len(), 3, "the three outputs, not the setups block");
        assert_eq!(
            found[0],
            KdeOutput {
                connector: "DP-3".to_owned(),
                hdr: true,
                sdr_brightness: Some(260.0),
                max_peak_override: Some(654.0),
            }
        );
        assert_eq!(
            found[1],
            KdeOutput {
                connector: "DP-1".to_owned(),
                hdr: true,
                sdr_brightness: Some(253.0),
                max_peak_override: Some(700.0),
            },
            "both of this rig's real outputs are in HDR"
        );
        assert_eq!(
            found[2],
            KdeOutput {
                connector: "HDMI-1".to_owned(),
                hdr: false,
                sdr_brightness: Some(120.0),
                max_peak_override: Some(400.0),
            },
            "the synthetic SDR output, for the never-select case"
        );
        assert_eq!(parse("not json"), None);
        assert_eq!(parse(r#"{"highDynamicRange": true,}"#), None, "trailing commas are not JSON");
    }

    /// The output is `LVINUX_HDR_OUTPUT`'s when that one is in HDR, else the
    /// first in HDR (file order: DP-3 before DP-1, both in HDR here); an
    /// output with `"highDynamicRange": false` is never selected, named or
    /// not, and another panel's calibration is not used in its place.
    /// (Sabotage: drop the `output.hdr` filter from the named lookup and the
    /// HDMI-1 case selects an SDR output.)
    #[test]
    fn an_hdr_output_is_selected_and_an_sdr_one_never_is() {
        let document = parse(KWIN).expect("the fixture is JSON");
        let found = outputs(&document);
        assert_eq!(
            select(&found, None).map(|o| o.connector.as_str()),
            Some("DP-3"),
            "both real outputs are in HDR, so the first in the file wins"
        );
        assert_eq!(
            select(&found, Some("DP-1")).map(|o| o.connector.as_str()),
            Some("DP-1"),
            "the named output, when it is in HDR, beats file order"
        );
        assert_eq!(
            select(&found, Some("HDMI-1")).map(|o| o.connector.as_str()),
            None,
            "an output not in HDR is never selected, named or not, and DP-3 is not used in its place"
        );
        let sdr_only = vec![KdeOutput {
            connector: "DP-1".to_owned(),
            hdr: false,
            sdr_brightness: Some(253.0),
            max_peak_override: Some(700.0),
        }];
        assert_eq!(select(&sdr_only, Some("DP-1")).map(|o| o.connector.as_str()), None);
        assert_eq!(select(&[], None).map(|o| o.connector.as_str()), None);
    }

    /// KDE's calibration beats DXGI's silent report; the environment beats
    /// KDE; the clamps are the ones the old code applied. (Sabotage: put the
    /// KDE arm before the environment arm in `calibrate` and the environment
    /// assertions go red.)
    #[test]
    fn kde_calibration_beats_dxgi_and_the_environment_beats_kde() {
        let silent = DXGI_OUTPUT_DESC1 { MinLuminance: 0.0, MaxLuminance: 0.0, MaxFullFrameLuminance: 0.0, ..Default::default() };
        let calibrated = KdeOutput {
            connector: "DP-3".to_owned(),
            hdr: true,
            sdr_brightness: Some(260.0),
            max_peak_override: Some(654.0),
        };
        let calibration = calibrate(Some(&silent), Some(&calibrated), |_| None);
        assert_eq!(
            (calibration.display.min, calibration.display.max, calibration.display.full),
            (0.001, 654.0, 654.0),
            "KDE's calibration fills what DXGI cannot report"
        );
        assert_eq!(calibration.paper, 260.0);
        assert!(!calibration.display.full_known, "no source named a full-frame peak");
        assert_eq!(
            (
                calibration.sources.paper,
                calibration.sources.min,
                calibration.sources.max,
                calibration.sources.full
            ),
            ("KDE", "default", "KDE", "unknown")
        );

        let asked = |name: &str| match name {
            "LVINUX_HDR_PAPER_WHITE" => Some(150.0),
            "LVINUX_HDR_MIN_NITS" => Some(0.01),
            "LVINUX_HDR_MAX_NITS" => Some(5000.0),
            "LVINUX_HDR_FULL_NITS" => Some(3000.0),
            _ => None,
        };
        let calibration = calibrate(Some(&silent), Some(&calibrated), asked);
        assert_eq!(
            (calibration.display.min, calibration.display.max, calibration.display.full),
            (0.01, 5000.0, 3000.0),
            "the environment beats KDE"
        );
        assert_eq!(calibration.paper, 150.0);
        assert_eq!(
            (
                calibration.sources.paper,
                calibration.sources.min,
                calibration.sources.max,
                calibration.sources.full
            ),
            ("environment", "environment", "environment", "environment")
        );

        let panel = DXGI_OUTPUT_DESC1 {
            MinLuminance: 0.005,
            MaxLuminance: 604.0,
            MaxFullFrameLuminance: 344.0,
            ..Default::default()
        };
        let calibration = calibrate(Some(&panel), None, |_| None);
        assert_eq!(
            (calibration.display.min, calibration.display.max, calibration.display.full),
            (0.005, 604.0, 344.0),
            "DXGI's values are used when KDE has none"
        );
        assert_eq!(
            (
                calibration.sources.paper,
                calibration.sources.min,
                calibration.sources.max,
                calibration.sources.full
            ),
            ("default", "DXGI", "DXGI", "DXGI")
        );

        let asked = |name: &str| match name {
            "LVINUX_HDR_MAX_NITS" => Some(20_000.0),
            "LVINUX_HDR_FULL_NITS" => Some(20_000.0),
            "LVINUX_HDR_MIN_NITS" => Some(0.0),
            _ => None,
        };
        let calibration = calibrate(Some(&panel), Some(&calibrated), asked);
        assert_eq!(
            (calibration.display.min, calibration.display.max, calibration.display.full),
            (0.001, 10_000.0, 10_000.0),
            "clamped to the panel's range"
        );

        let bright = KdeOutput { sdr_brightness: Some(600.0), ..calibrated };
        assert_eq!(calibrate(None, Some(&bright), |_| None).paper, 500.0, "paper white clamped");
    }

    /// With a KWin output selected, its calibration is authoritative: DXGI's
    /// `min` and full-frame value describe a possibly different panel
    /// (`output_desc` picks the first in HDR, `select` its own) and are not
    /// mixed in. With the switch off the old merge uses them. (Sabotage: drop
    /// the `dxgi_fills` guard on `min` and the 0.001 reads 0.005; drop it on
    /// `full` and the unknown peak becomes DXGI's 344.)
    #[test]
    fn a_selected_kde_output_makes_dxgi_fill_nothing() {
        let panel = DXGI_OUTPUT_DESC1 {
            MinLuminance: 0.005,
            MaxLuminance: 604.0,
            MaxFullFrameLuminance: 344.0,
            ColorSpace: DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            ..Default::default()
        };
        let kde = KdeOutput {
            connector: "DP-3".to_owned(),
            hdr: true,
            sdr_brightness: Some(260.0),
            max_peak_override: Some(654.0),
        };
        let c = calibrate_with(
            Some(&panel),
            Some(&kde),
            |_| None,
            Merge { kde_first: true, unknown_maxfall: true },
        );
        assert_eq!(
            (c.display.min, c.display.max, c.display.full),
            (0.001, 654.0, 654.0),
            "KDE's calibration is the whole answer; the peak fills the title's triple"
        );
        assert!(!c.display.full_known, "DXGI's full-frame value is another panel's");
        assert_eq!(
            (c.sources.min, c.sources.max, c.sources.full),
            ("default", "KDE", "unknown")
        );
        // The old mixing takes DXGI's floor and full-frame value.
        let c = calibrate_with(
            Some(&panel),
            Some(&kde),
            |_| None,
            Merge { kde_first: false, unknown_maxfall: false },
        );
        assert_eq!((c.display.min, c.display.max, c.display.full), (0.005, 654.0, 344.0));
        assert!(c.display.full_known);
        // With no KDE output DXGI describes the display and fills both.
        let c = calibrate_with(
            Some(&panel),
            None,
            |_| None,
            Merge { kde_first: true, unknown_maxfall: true },
        );
        assert_eq!((c.display.min, c.display.max, c.display.full), (0.005, 604.0, 344.0));
        assert!(c.display.full_known);
        // The HDR evidence still comes from either source: a KDE-only run
        // stays HDR even though DXGI reports SDR.
        assert!(c.dxgi_hdr);
        assert_eq!(evidence(false, true), Some("KDE"));
    }

    /// KWin can leave `maxPeakBrightnessOverride` out (or store 0), so the
    /// selected output names no peak. DXGI's max then belongs to the
    /// independent pick's panel — two panels here: KDE selects DP-3 with no
    /// override, DXGI's first-in-HDR is DP-1 at 700 nits. The 700 must not
    /// become DP-3's MaxCLL/MaxMasteringLuminance: the neutral default is
    /// what a silent DXGI peak already got. (Sabotage: drop the `dxgi_fills`
    /// guard from the `max` arm and this test reads 700.)
    #[test]
    fn a_selected_kde_output_without_a_peak_does_not_take_another_panels_report() {
        let document = parse(
            r#"[
                { "name": "outputs", "data": [
                    { "connectorName": "DP-1", "highDynamicRange": true,
                      "maxPeakBrightnessOverride": 700, "sdrBrightness": 253 },
                    { "connectorName": "DP-3", "highDynamicRange": true, "sdrBrightness": 260 }
                ] }
            ]"#,
        )
        .expect("the two-panel config parses");
        let found = outputs(&document);
        assert_eq!(
            select(&found, None).map(|o| o.connector.as_str()),
            Some("DP-1"),
            "the independent pick's panel comes first"
        );
        let selected = select(&found, Some("DP-3")).expect("DP-3 is in HDR");
        assert_eq!(selected.max_peak_override, None, "KWin records no peak for DP-3");
        // DXGI's report describes DP-1, at 700 nits.
        let other = DXGI_OUTPUT_DESC1 {
            MinLuminance: 0.05,
            MaxLuminance: 700.0,
            MaxFullFrameLuminance: 700.0,
            ColorSpace: DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            ..Default::default()
        };
        let c = calibrate_with(
            Some(&other),
            Some(selected),
            |_| None,
            Merge { kde_first: true, unknown_maxfall: true },
        );
        assert_eq!(
            (c.display.min, c.display.max, c.display.full),
            (0.001, 1000.0, 1000.0),
            "DP-3's calibration keeps the neutral range, not DP-1's"
        );
        assert_eq!((c.sources.min, c.sources.max, c.sources.full), ("default", "default", "unknown"));
        assert!(!c.display.full_known, "DP-1's full-frame value is another panel's");
        let fixed = metadata(c.display);
        assert_eq!(fixed.MaxContentLightLevel, 1000, "MaxCLL does not carry DP-1's 700");
        assert_eq!(fixed.MaxMasteringLuminance, 1000, "MaxMasteringLuminance does not carry DP-1's 700");
        assert_ne!(fixed.MaxContentLightLevel, 700);
        // The old mixing writes DP-1's peak into DP-3's metadata; that is
        // the red this guard removes.
        let old = calibrate_with(
            Some(&other),
            Some(selected),
            |_| None,
            Merge { kde_first: false, unknown_maxfall: false },
        );
        assert_eq!((old.display.max, old.display.full), (700.0, 700.0));
        assert_eq!(metadata(old.display).MaxContentLightLevel, 700);
    }

    /// MaxFALL is not fabricated from the panel peak: without a source that
    /// names a full-frame level the field is 0 (unknown) while MaxCLL keeps
    /// its peak. (Sabotage: pass `display.max` to nits16 and the first
    /// assertion reads 1000.)
    #[test]
    fn max_fall_is_unknown_without_a_full_frame_source() {
        let unknown = metadata(Display { min: 0.001, max: 1000.0, full: 1000.0, full_known: false });
        assert_eq!(unknown.MaxFrameAverageLightLevel, 0, "no frame-average claim");
        assert_eq!(unknown.MaxContentLightLevel, 1000, "MaxCLL stays the peak");
        assert_eq!(unknown.MaxMasteringLuminance, 1000);
        // A named full-frame peak is still written, clamped to the peak.
        let named = metadata(Display { min: 0.001, max: 1000.0, full: 344.0, full_known: true });
        assert_eq!(named.MaxFrameAverageLightLevel, 344);
    }

    /// KWin's `"highDynamicRange": true` is evidence the display is in HDR
    /// when DXGI reports SDR — the Wayland case, where upstream Wine tags
    /// the surface but tells Win32 apps SDR. (Sabotage: answer only for
    /// `dxgi_hdr` and the KDE-only case goes red.)
    #[test]
    fn kde_hdr_is_evidence_when_dxgi_reports_sdr() {
        assert_eq!(evidence(false, true), Some("KDE"));
        assert_eq!(evidence(true, false), Some("DXGI"));
        assert_eq!(evidence(true, true), Some("DXGI and KDE"));
        assert_eq!(evidence(false, false), None);
        let hdr10 = DXGI_OUTPUT_DESC1 {
            ColorSpace: DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            ..Default::default()
        };
        let calibrated = KdeOutput {
            connector: "DP-3".to_owned(),
            hdr: true,
            sdr_brightness: None,
            max_peak_override: None,
        };
        let calibration = calibrate(Some(&hdr10), Some(&calibrated), |_| None);
        assert!(calibration.dxgi_hdr && calibration.kde_hdr);
        let calibration = calibrate(Some(&DXGI_OUTPUT_DESC1::default()), Some(&calibrated), |_| None);
        assert!(!calibration.dxgi_hdr && calibration.kde_hdr, "DXGI SDR, KDE HDR");
    }

    /// A colour space the frame asks for and the chain refuses must not be
    /// recorded: the next present's early return (`current == wanted`) then
    /// asks again instead of reporting HDR10 over a chain that stayed SDR.
    /// (Sabotage: record the refused space in `settled` and this test — and
    /// the const checks below — go red.)
    #[test]
    fn a_refused_hdr10_set_leaves_the_chain_sdr_to_ask_again() {
        let sdr = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        let hdr10 = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        // Present 1: HDR10 is asked for and the check says it can be
        // presented, and then the chain refuses it. What is recorded is
        // what the chain was in: SDR.
        let (current, hdr10_now) = settled(hdr10, true, false, Some(sdr));
        assert_eq!(current.map(|space| space.0), Some(sdr.0), "the refused space is not recorded");
        assert!(!hdr10_now, "the frame is presented SDR");
        // Present 2: the early return asks `current == wanted`, which no
        // longer holds, so the chain is asked again rather than reported
        // HDR10 over an SDR chain.
        assert_ne!(current.map(|space| space.0), Some(hdr10.0), "the next present must ask again");
        // A set the chain takes records the space it took.
        let (current, hdr10_now) = settled(hdr10, true, true, Some(sdr));
        assert_eq!(current.map(|space| space.0), Some(hdr10.0));
        assert!(hdr10_now);
        // The check saying the space is not presentable asks for SDR; taken,
        // the chain is SDR. Refused too, it stays where it was.
        let (current, hdr10_now) = settled(hdr10, false, true, Some(sdr));
        assert_eq!(current.map(|space| space.0), Some(sdr.0));
        assert!(!hdr10_now);
        let (current, hdr10_now) = settled(hdr10, false, false, None);
        assert!(current.is_none() && !hdr10_now, "a refused set from no state leaves none");
    }

    /// The same decisions, evaluated at compile time by `cargo xwin check
    /// --all-targets` on this lane's host (no Windows to run the test
    /// above): a refused HDR10 set from SDR must leave SDR and report SDR,
    /// and an accepted one must record HDR10.
    const _: () = {
        let (current, hdr10_now) = settled(
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            true,
            false,
            Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709),
        );
        match current {
            Some(space) => assert!(space.0 == DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709.0),
            None => panic!("a refused set from SDR must leave SDR"),
        }
        assert!(!hdr10_now);
        let (current, hdr10_now) = settled(
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            true,
            true,
            Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709),
        );
        match current {
            Some(space) => assert!(space.0 == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0),
            None => panic!("an accepted HDR10 set must record it"),
        }
        assert!(hdr10_now);
    };

    /// DXGI's default colour space for a new flip-model chain: G22 / BT.709
    /// on every format but `R16G16B16A16_FLOAT`, whose chains are in scRGB —
    /// so an SDR word on an FP16 chain must be asked for, or the chain stays
    /// scRGB while the host records SDR and presents gamma-2.2 bytes as
    /// linear light. (Sabotage: drop the format arm of `is_chain_default`
    /// and the FP16 assertions go red; the 8-bit ones stay green.)
    #[test]
    fn an_sdr_word_is_asked_for_on_an_fp16_chain() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        let sdr = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        let hdr10 = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        // A new 8-bit chain is in G22 already: nothing to ask.
        assert!(is_chain_default(sdr, DXGI_FORMAT_B8G8R8A8_UNORM, None, false));
        // A new FP16 chain is in scRGB: the SDR word is asked for.
        assert!(!is_chain_default(sdr, DXGI_FORMAT_R16G16B16A16_FLOAT, None, false));
        // A chain already told a space is left alone (the repeat branch).
        assert!(!is_chain_default(sdr, DXGI_FORMAT_B8G8R8A8_UNORM, Some(sdr), false));
        assert!(!is_chain_default(sdr, DXGI_FORMAT_R16G16B16A16_FLOAT, Some(sdr), false));
        // HDR10 is never a chain default, on either format.
        assert!(!is_chain_default(hdr10, DXGI_FORMAT_B8G8R8A8_UNORM, None, false));
        assert!(!is_chain_default(hdr10, DXGI_FORMAT_R16G16B16A16_FLOAT, None, false));
    }

    /// A chain whose buffers were made again must not be taken for a fresh
    /// one. `host` clears the recorded colour space on a successful
    /// `ResizeBuffers` so the next ask is made, but vkd3d-proton recreates
    /// the Vulkan swapchain with the last request's colour space: an SDR
    /// word on an 8-bit chain after a resize is therefore asked for, not
    /// skipped as the chain's gamma-2.2 default while the chain scans out
    /// the PQ it kept. Only a chain never served before is a fresh one.
    /// (Sabotage: drop the `!reset` term from `is_chain_default` and the
    /// reset assertions go red; answer `is_reset` for every chain and the
    /// fresh ones go red.)
    #[test]
    fn a_resized_chain_asks_for_the_sdr_word_instead_of_assuming_its_default() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        let sdr = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        // A fresh chain's `None` is "nothing asked yet", not a reset.
        assert!(!is_reset(None, false));
        assert!(is_reset(None, true), "a served chain whose record was cleared was reset");
        assert!(!is_reset(Some(sdr), true), "a recorded space is not a reset");
        // Fresh: DXGI's default is the word, so the ask is skipped.
        assert!(is_chain_default(sdr, DXGI_FORMAT_B8G8R8A8_UNORM, None, false));
        // Reset: the chain may still be in the last request's space (PQ
        // after leaving HDR10): ask.
        assert!(!is_chain_default(sdr, DXGI_FORMAT_B8G8R8A8_UNORM, None, true));
        // The repeat branch handles a recorded space; this decision never
        // sees one as a default.
        assert!(!is_chain_default(sdr, DXGI_FORMAT_B8G8R8A8_UNORM, Some(sdr), true));
        assert!(!is_chain_default(sdr, DXGI_FORMAT_R16G16B16A16_FLOAT, None, true));
    }

    /// The same decision at compile time, as `settled`'s checks above: an
    /// FP16 chain's default is not G22, and a reset chain's default cannot
    /// be assumed, so the SDR word is asked for in both.
    const _: () = {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        assert!(is_chain_default(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT_B8G8R8A8_UNORM, None, false));
        assert!(!is_chain_default(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT_R16G16B16A16_FLOAT, None, false));
        assert!(!is_chain_default(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT_B8G8R8A8_UNORM, None, true));
    };

    /// The reset bookkeeping behind [`chain_was_reset`]: the first sight of a
    /// pointer is fresh, so a cleared record on it is "nothing asked yet",
    /// not a reset; the same pointer again is served, and a cleared record on
    /// it is the resize reset. Another pointer is fresh, and a repeat of it
    /// is served. (Sabotage: invert `seen_before`'s comparison and the fresh
    /// and served arms swap.)
    #[test]
    fn a_chain_pointer_is_served_only_after_its_first_sight() {
        let sdr = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        let last = AtomicIsize::new(0);
        // A fresh chain's cleared record is "nothing asked yet", not a reset.
        assert!(!is_reset(None, seen_before(&last, 0x1000)), "first sight: fresh");
        // A recorded space on a served pointer is no reset either.
        assert!(!is_reset(Some(sdr), seen_before(&last, 0x1000)), "same pointer, recorded space");
        // The same pointer with its record cleared by a resize is a reset.
        assert!(is_reset(None, seen_before(&last, 0x1000)), "served chain, record cleared: a reset");
        // Repeats keep the answer while the record stays cleared.
        assert!(is_reset(None, seen_before(&last, 0x1000)), "repeated present: still a reset");
        // Another chain is fresh: its first present asks its own question.
        assert!(!is_reset(None, seen_before(&last, 0x2000)), "another pointer: fresh");
        // And its second sight is served, so a cleared record resets it too.
        assert!(is_reset(None, seen_before(&last, 0x2000)), "its second sight: served");
    }

    /// The HDR10 struct's primaries and white point: BT.2020's RGB and D65
    /// in DXGI's 1/50000 units — red (0.708, 0.292), green (0.170, 0.797),
    /// blue (0.131, 0.046), white (0.3127, 0.3290) — rounded, not truncated.
    /// (Sabotage: take `units as u16` before `.round()` and 0.292's 14600
    /// and 0.3127's 15635 go one unit low — the only two constants whose
    /// f64 product lands just under a whole unit, measured — and the red and
    /// white assertions go red; scale by 10_000 instead of 50_000 and every
    /// value goes red.)
    #[test]
    fn the_hdr10_primaries_are_bt2020_and_d65_in_fifty_thousandths() {
        let metadata = metadata(Display { min: 0.001, max: 1000.0, full: 1000.0, full_known: true });
        assert_eq!(metadata.RedPrimary, [35_400, 14_600]);
        assert_eq!(metadata.GreenPrimary, [8_500, 39_850]);
        assert_eq!(metadata.BluePrimary, [6_550, 2_300]);
        assert_eq!(metadata.WhitePoint, [15_635, 16_450]);
        // The helper's boundaries: at and below zero, and above u16's range.
        assert_eq!(chromaticity(0.0), 0);
        assert_eq!(chromaticity(-1.0), 0);
        assert_eq!(chromaticity(2.0), u16::MAX);
        assert_eq!(chromaticity(f64::NAN), 0);
    }

    /// Content light levels are rounded to nearest and clamped to
    /// 1..=65535: a level of 0 is read as unknown, so a dark or NaN input
    /// must still emit 1. (Sabotage: drop `.max(1.0)` and the zero, 0.4 and
    /// NaN cases go red; drop the rounding and the 4000.6 case goes red.)
    #[test]
    fn content_light_levels_round_and_never_emit_zero() {
        assert_eq!(nits16(0.0), 1, "0 is unknown, not a light level");
        assert_eq!(nits16(0.4), 1);
        assert_eq!(nits16(1.0), 1);
        assert_eq!(nits16(1.4), 1);
        assert_eq!(nits16(4000.0), 4000);
        assert_eq!(nits16(4000.4), 4000);
        assert_eq!(nits16(4000.6), 4001);
        assert_eq!(nits16(65_535.0), 65_535);
        assert_eq!(nits16(65_535.6), 65_535, "clamped to the field's range");
        assert_eq!(nits16(1.0e9), 65_535);
        assert_eq!(nits16(-5.0), 1);
        assert_eq!(nits16(f32::NAN), 1);
        assert_eq!(nits16(f32::INFINITY), 65_535);
    }

    /// The mastering luminance: `max` in whole nits as `u32`, `min` in
    /// 1/10000ths of a nit; both floor at 1 and saturate at `u32::MAX`.
    /// (Sabotage: drop the 10_000 scale for `min` and the 0.001 case reads
    /// 1 — the floor, not 0 — instead of 10.)
    #[test]
    fn mastering_luminance_is_whole_nits_and_ten_thousandths() {
        let measured = metadata(Display { min: 0.001, max: 1000.0, full: 344.0, full_known: true });
        assert_eq!(measured.MaxMasteringLuminance, 1000);
        assert_eq!(measured.MinMasteringLuminance, 10, "0.001 nits is ten units of 0.0001 nit");
        assert_eq!(measured.MaxContentLightLevel, 1000);
        assert_eq!(measured.MaxFrameAverageLightLevel, 344);

        let dark = metadata(Display { min: 0.00004, max: 0.2, full: 0.2, full_known: true });
        assert_eq!(dark.MaxMasteringLuminance, 1, "rounded up to the floor");
        assert_eq!(dark.MinMasteringLuminance, 1, "0.4 rounds to 0, floored to 1");

        let huge = metadata(Display { min: 0.001, max: 1.0e10, full: 1.0e10, full_known: true });
        assert_eq!(huge.MaxMasteringLuminance, u32::MAX, "saturates, never wraps");
        assert_eq!(huge.MaxContentLightLevel, 65_535);
        assert_eq!(huge.MaxFrameAverageLightLevel, 65_535);
    }

    /// A minimum above the maximum cannot be written as valid HDR10: it is
    /// pulled down to the peak's 1/10000ths. (Sabotage: drop the `min(max…)`
    /// and the minimum reads 50 000 units over a 3-nit peak.)
    #[test]
    fn a_min_above_the_max_is_pulled_to_the_peak() {
        let metadata = metadata(Display { min: 5.0, max: 3.0, full: 2.0, full_known: true });
        assert_eq!(metadata.MaxMasteringLuminance, 3);
        assert_eq!(metadata.MinMasteringLuminance, 30_000, "3 nits is 30000 units of 0.0001 nit");
        assert!(metadata.MinMasteringLuminance <= metadata.MaxMasteringLuminance * 10_000);
    }

    /// A full-frame level above the peak cannot be HDR10's MaxFALL: it is
    /// pulled to the peak, the same value the content light level reports.
    /// (Sabotage: pass `display.full` unchanged to `nits16` and the 4000
    /// case reads 4000 over a 1000-nit peak.)
    #[test]
    fn a_full_frame_above_the_peak_is_pulled_to_it() {
        let metadata = metadata(Display { min: 0.001, max: 1000.0, full: 4000.0, full_known: true });
        assert_eq!(metadata.MaxContentLightLevel, 1000);
        assert_eq!(metadata.MaxFrameAverageLightLevel, 1000, "MaxFALL follows the peak");
    }

    /// The metadata one present settles to, through the pure decision
    /// `present` consults: a refused set is not a colour-space change and
    /// answers `Skip` however the switch is set; with the switch off nothing
    /// is written either; with it on, HDR10 when the settle is HDR10, a
    /// clear when the chain carried HDR10 or a resize may have left its
    /// metadata behind, and nothing on an SDR chain that never carried it.
    /// Only an accepted change reaches a call — `present`'s repeat and
    /// chain-default early returns skip the ask — so repeated presents write
    /// nothing. (Sabotage: answer `Hdr10` unconditionally and the SDR arms
    /// go red; drop the `accepted` gate and the refused arms go red; drop
    /// the `enabled` gate and the switch-off arms go red; swap `Clear` and
    /// `Skip` and the carried-HDR10 arm goes red.)
    #[test]
    fn metadata_is_written_once_per_accepted_colour_space_change() {
        // A refused set is not a colour-space change: no call, switch or
        // no switch.
        for enabled in [false, true] {
            for (settled_hdr10, was_hdr10, pending_clear) in
                [(false, false, false), (false, true, false), (false, false, true), (true, true, true)]
            {
                assert_eq!(
                    metadata_write(false, enabled, settled_hdr10, was_hdr10, pending_clear),
                    MetadataWrite::Skip,
                    "a refused set is not a colour-space change"
                );
            }
        }
        // An accepted change with the switch off writes nothing either.
        for (settled_hdr10, was_hdr10, pending_clear) in
            [(false, false, false), (false, true, false), (false, false, true), (true, false, false)]
        {
            assert_eq!(
                metadata_write(true, false, settled_hdr10, was_hdr10, pending_clear),
                MetadataWrite::Skip,
                "LVINUX_HDR_METADATA=0: no metadata call"
            );
        }
        // An accepted change with the switch on.
        assert_eq!(metadata_write(true, true, true, false, false), MetadataWrite::Hdr10);
        assert_eq!(metadata_write(true, true, true, true, false), MetadataWrite::Hdr10);
        assert_eq!(metadata_write(true, true, false, true, false), MetadataWrite::Clear);
        assert_eq!(metadata_write(true, true, false, false, false), MetadataWrite::Skip);

        // `settled`'s answers feed it: SDR -> HDR10 accepted writes, and
        // HDR10 -> SDR accepted clears.
        let sdr = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        let hdr10 = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        let (_, hdr10_now) = settled(hdr10, true, true, Some(sdr));
        assert_eq!(
            metadata_write(true, true, hdr10_now, space_is_hdr10(Some(sdr)), false),
            MetadataWrite::Hdr10
        );
        let (now, hdr10_now) = settled(sdr, true, true, Some(hdr10));
        assert_eq!(now.map(|space| space.0), Some(sdr.0));
        assert_eq!(
            metadata_write(true, true, hdr10_now, space_is_hdr10(Some(hdr10)), false),
            MetadataWrite::Clear
        );
        // A refused HDR10 set is not a change: the decision answers Skip and
        // the recorded space stays SDR.
        let (now, hdr10_now) = settled(hdr10, true, false, Some(sdr));
        assert_eq!(now.map(|space| space.0), Some(sdr.0));
        assert!(!hdr10_now);
        assert_eq!(
            metadata_write(false, true, hdr10_now, space_is_hdr10(Some(sdr)), false),
            MetadataWrite::Skip
        );
    }

    /// A resize can leave HDR10 metadata live on a chain that comes back
    /// SDR: vkd3d-proton recreates the Vulkan swapchain with the last
    /// request's `dxgi_hdr_metadata`, and the host's reset erased the
    /// recorded HDR10 space, so the settle looks like an SDR chain that
    /// never carried metadata (`was_hdr10` false). The pending clear makes
    /// the first accepted settle issue `DXGI_HDR_METADATA_TYPE_NONE` anyway.
    /// A settle to HDR10 writes fresh metadata, which replaces what the
    /// recreated chain carried; a refused set or the switch off still
    /// issues nothing. (Sabotage: drop `pending_clear` from the `Clear` arm
    /// and the reset assertions go red.)
    #[test]
    fn a_resized_chain_clears_metadata_it_may_still_carry() {
        assert_eq!(
            metadata_write(true, true, false, false, true),
            MetadataWrite::Clear,
            "the reset erased was_hdr10; the recreated chain may still carry the metadata"
        );
        assert_eq!(
            metadata_write(true, true, false, false, false),
            MetadataWrite::Skip,
            "without a reset an SDR settle on a chain that never carried HDR10 clears nothing"
        );
        assert_eq!(metadata_write(true, true, false, true, true), MetadataWrite::Clear);
        assert_eq!(
            metadata_write(true, true, true, false, true),
            MetadataWrite::Hdr10,
            "a fresh write replaces the metadata wholesale"
        );
        assert_eq!(metadata_write(true, false, false, false, true), MetadataWrite::Skip, "LVINUX_HDR_METADATA=0");
        assert_eq!(metadata_write(false, true, false, false, true), MetadataWrite::Skip, "a refused set is not a settle");
    }

    /// A clear that did not succeed is still owed: the pending flag records
    /// work the recreated chain needs, and same-space presents early-return,
    /// so nothing else would ever retry it. The kept flag reaches the next
    /// accepted settle's decision, which clears once more. (Sabotage: consume
    /// the flag regardless of the call's answer — `pending && wrote`, or
    /// `false` — and the failed-clear arms go red.)
    #[test]
    fn a_failed_clear_keeps_the_pending_clear() {
        assert!(!pending_clear_after(true, true), "a successful clear consumes the flag");
        assert!(pending_clear_after(true, false), "a failed TYPE_NONE clear stays owed");
        assert!(!pending_clear_after(false, true), "nothing was owed");
        assert!(!pending_clear_after(false, false), "nothing owed, nothing kept");

        // The kept flag reaches a call: the next accepted SDR settle on a
        // chain that never carried HDR10 — the reset erased `was_hdr10` —
        // still decides to clear.
        let pending = pending_clear_after(true, false);
        assert_eq!(
            metadata_write(true, true, false, false, pending),
            MetadataWrite::Clear,
            "the failed clear is retried by the next accepted settle"
        );
        // Without the flag, the same settle is the fresh-chain skip: nothing
        // to do, and no call.
        assert_eq!(metadata_write(true, true, false, false, false), MetadataWrite::Skip);
    }

    /// [`metadata_enabled`]'s polarity through the same [`switch_on`] the
    /// production read calls: on unless the value is exactly `0`; unset is
    /// on. The variable's name and the production reader's delegation are
    /// pinned by the test below, the read-once cache by the one after it.
    /// (Sabotage: flip `!=` to `==` in `switch_on` and the set-value cases
    /// go red — the `0` arm and the other-value loop; the unset arm stays
    /// green, because `Option::is_none_or` answers true for `None` either
    /// way.)
    #[test]
    fn the_metadata_switch_is_on_unless_exactly_zero() {
        assert!(switch_on(None), "unset: metadata is on");
        for value in ["", "1", "2", "true", "00", " 0", "0 "] {
            assert!(switch_on(Some(std::ffi::OsStr::new(value))), "{value:?}");
        }
        assert!(!switch_on(Some(std::ffi::OsStr::new("0"))), "exactly 0 turns it off");
    }

    /// The production reader delegates with the right variable's name and
    /// polarity: [`metadata_switch`] asks `read` for `LVINUX_HDR_METADATA`
    /// and maps the value as [`switch_on`] does. A renamed variable or a
    /// negated answer turns this red without moving the process environment.
    /// (The diagnostics branch is `toggled!`'s one line, where `switch.rs`
    /// owns the name and the `LVINUX_AB` phase.) (Sabotage: change the
    /// constant to another name and the name assertion goes red; negate
    /// [`switch_on`] and the value arms go red.)
    #[test]
    fn the_metadata_reader_asks_for_lvinux_hdr_metadata_and_maps_its_value() {
        let mut asked = None;
        let off = metadata_switch(|name| {
            asked = Some(name.to_owned());
            Some(std::ffi::OsString::from("0"))
        });
        assert_eq!(asked.as_deref(), Some("LVINUX_HDR_METADATA"), "the production variable");
        assert!(!off, "0 turns the metadata off");
        assert!(metadata_switch(|_| None), "unset: on");
        assert!(metadata_switch(|_| Some(std::ffi::OsString::from("1"))), "any other value keeps it on");
        assert!(metadata_switch(|_| Some(std::ffi::OsString::new())), "an empty value is not 0");
    }

    /// The ordinary build reads the switch once and caches it, as every
    /// switch in `switch.rs` does: a second call does not see the variable
    /// change. Started from `1` so the initializer must answer the on
    /// direction; from `0` an always-false initializer passed this suite.
    /// The cache can pin one direction only, so the test then calls
    /// [`metadata_read`], the initializer's body, directly and uncached: it
    /// must answer `0` off and `1` on, the off direction the pinned cache
    /// cannot observe. This is the test binary's only caller of
    /// [`metadata_enabled`] and [`metadata_read`], so the variable can be
    /// moved safely; it is removed afterwards. (Sabotage:
    /// `*ON.get_or_init(|| false)` makes the first assertion red;
    /// [`metadata_read`] negated, or answering on for `0`, makes the direct
    /// assertion red; drop the `OnceLock` — read the variable per call —
    /// and the second cached assertion goes red.)
    #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
    #[test]
    fn the_metadata_switch_is_read_once() {
        // SAFETY: on Windows `set_var` and `remove_var` are always sound,
        // single- or multi-threaded (std's own safety contract). The
        // discipline that keeps the result reliable is that no other test
        // reads `LVINUX_HDR_METADATA` or calls `metadata_enabled` /
        // `metadata_read`: `ab.rs` (whose test reads `LVINUX_AB`) is
        // compiled only with the features that exclude this test. The
        // variable is removed below.
        unsafe {
            std::env::set_var("LVINUX_HDR_METADATA", "1");
        }
        assert!(metadata_enabled(), "the first read sees 1: the on direction is mapped");
        // SAFETY: as above; the cached answer does not consult the
        // environment again.
        unsafe {
            std::env::set_var("LVINUX_HDR_METADATA", "0");
        }
        assert!(metadata_enabled(), "read once: the change to 0 is not seen");
        // SAFETY: as above; read uncached, so this call does consult the
        // environment.
        assert!(!metadata_read(), "the initializer's body maps 0 off");
        // SAFETY: as above.
        unsafe {
            std::env::set_var("LVINUX_HDR_METADATA", "1");
        }
        assert!(metadata_read(), "and maps any other value on");
        // SAFETY: as above.
        unsafe {
            std::env::remove_var("LVINUX_HDR_METADATA");
        }
    }

    /// The diagnostics build composes `metadata_enabled` from `toggled!` —
    /// the authority in `switch.rs`, which follows a `LVINUX_AB` phase and
    /// caches the first value it reads — handing it [`METADATA_VARIABLE`]
    /// itself, so the constant is live in this build and the assertion
    /// below pins the actual production argument's value. The polarity
    /// `toggled!` applies is [`switch_on`]'s, exercised through
    /// [`metadata_switch`] on values. No environment is read or moved; the
    /// read-once cache is `toggled!`'s, in `switch.rs`, and not this lane's.
    /// (Sabotage: change [`METADATA_VARIABLE`]'s value and the pin goes
    /// red; negate [`switch_on`] and the value arms go red.)
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    #[test]
    fn the_diagnostics_metadata_switch_pins_the_variable_and_polarity() {
        assert_eq!(METADATA_VARIABLE, "LVINUX_HDR_METADATA", "the constant production hands `toggled!`");
        // The mapping `toggled!` applies to the value it reads: on unless
        // exactly 0, on when unset. Values, not the environment.
        assert!(!metadata_switch(|_| Some(std::ffi::OsString::from("0"))), "0 is off");
        assert!(metadata_switch(|_| Some(std::ffi::OsString::from("1"))), "1 is on");
        assert!(metadata_switch(|_| None), "unset is on");
    }

    /// The metadata slice's length is `SetHDRMetaData`'s `Size`, which DXGI
    /// requires to equal `sizeof(DXGI_HDR_METADATA_HDR10)` (dxgi1_5.h: 28
    /// bytes). A binding whose layout grew would make every call fail; this
    /// pins it.
    #[test]
    fn the_hdr10_metadata_struct_is_the_size_dxgi_expects() {
        assert_eq!(size_of::<DXGI_HDR_METADATA_HDR10>(), 28);
    }
}
