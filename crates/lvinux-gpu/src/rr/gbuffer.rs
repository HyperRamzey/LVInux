//! The title's G-buffer, watched while DLSS Ray Reconstruction is the
//! upscaler ([`crate::streamline`]): its guides (diffuse and specular albedo,
//! normals, roughness) come from the targets of the title's opaque deferred
//! pass. Ported from the fork's `larp-gpu` `gbuffer.rs` (GimmzyLARP), itself
//! from DropItLikeItsHot (`dilih-gpu` `streamline/rr.rs`).
//!
//! The set (`known-pipelines.bin`: 5,427 opaque deferred pipelines declare
//! it) is `[29, 28, 28, 28, 34, 28]` with depth: RGBA8 sRGB, RGBA8 x3,
//! RG16F, RGBA8. Read from its pixel shaders' translations:
//!
//! - 0 (sRGB): `base * (1 - metalness)`, the diffuse albedo.
//! - 1: red smoothness (`1 - roughness`); green, blue, alpha a 24-bit
//!   octahedral world normal, 12 bits a side, low byte in green.
//! - 2: `sqrt(1 - sqrt(1 - F0))` per channel: the specular albedo, encoded.
//! - 4 (RG16F): motion vectors; 3 and 5: no guide.
//!
//! Slots 0 to 2 go through [`crate::rr::decode`] before they are handed to
//! ray reconstruction. The classifier is exact: any other target set (the
//! blended decals' six RGBA8 targets, a lit pass's, a size that changed) is
//! not the G-buffer and leaves the last seen one in place until it goes
//! stale ([`FRESH_FRAMES`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

// DXGI formats of the title's deferred pass.
const RGBA8_UNORM: u32 = 28;
const RGBA8_UNORM_SRGB: u32 = 29;
const RG16_FLOAT: u32 = 34;
/// The G-buffer's colour targets.
const COLOUR_TARGETS: usize = 6;
/// The slot of the motion vectors.
const MOTION_SLOT: usize = 4;
/// The slots the guides are read from: albedo, normals with smoothness,
/// specular.
const GUIDE_SLOTS: [usize; 3] = [0, 1, 2];

/// Frames a G-buffer seen stays good for the upscaling (its targets are the
/// same textures from frame to frame; this drops a set the title stopped
/// binding: a menu, a load).
pub(crate) const FRESH_FRAMES: u64 = 8;

/// Whether a render target set (eight colour formats, then depth's) is the
/// title's G-buffer: RGBA8 (sRGB or not) in slots 0 to 3 and 5, RG16F in
/// slot 4, nothing in 6 and 7, with depth. Its blended decal pipelines draw
/// into six RGBA8 targets instead.
pub(crate) fn is_gbuffer(formats: &[u32; 9]) -> bool {
    let rgba8 = |f: u32| f == RGBA8_UNORM || f == RGBA8_UNORM_SRGB;
    (0..COLOUR_TARGETS).all(|s| {
        if s == MOTION_SLOT {
            formats[s] == RG16_FLOAT
        } else {
            rgba8(formats[s])
        }
    }) && formats[COLOUR_TARGETS..8].iter().all(|&f| f == 0)
        && formats[8] != 0
}

/// Whether a G-buffer seen at frame `seen` of `size` can guide an upscaling
/// at frame `now` of a `render`-sized scene.
fn usable(seen: u64, now: u64, size: [u32; 2], render: [u32; 2]) -> Result<(), &'static str> {
    if now.saturating_sub(seen) > FRESH_FRAMES {
        return Err("no G-buffer bound in the last frames");
    }
    if size[0] < render[0] || size[1] < render[1] {
        return Err("the G-buffer is smaller than the scene");
    }
    Ok(())
}

/// Binds are watched (ray reconstruction was asked for and can run, or the
/// probe is on).
static WATCHING: AtomicBool = AtomicBool::new(false);

/// Has render target binds shown to [`targets_bound`]: the upscaler was made
/// with ray reconstruction, or `LVINUX_RR_PROBE=1` asks for the probe line
/// without switching the upscaling.
pub(crate) fn watch(on: bool) {
    WATCHING.store(on, Relaxed);
}

/// Whether render target binds are to be shown to [`targets_bound`]. The
/// probe watches even when ray reconstruction is off: a run with
/// `LVINUX_RR_PROBE=1` says once whether the title's G-buffer was found, and
/// changes nothing else.
pub(crate) fn watching() -> bool {
    WATCHING.load(Relaxed) || crate::asked_for!("LVINUX_RR_PROBE")
}

/// The last G-buffer bound: the title resources in the guide slots, whether
/// the albedo target was bound sRGB, its size and the frame.
struct Seen {
    slots: [usize; 3],
    albedo_srgb: bool,
    size: [u32; 2],
    frame: u64,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// Render targets were bound (`crate::draw`): `formats` as [`is_gbuffer`]
/// takes them, `slots` the title's resources in the colour slots (0 where
/// none). Kept if they are the G-buffer.
pub(crate) fn targets_bound(formats: &[u32; 9], slots: &[usize; 8]) {
    if !watching() || !is_gbuffer(formats) {
        return;
    }
    let Some(first) = crate::resource::host_resource(slots[0] as crate::object::This) else {
        return;
    };
    // SAFETY: a live texture.
    let desc = unsafe { first.GetDesc() };
    let seen = Seen {
        slots: GUIDE_SLOTS.map(|s| slots[s]),
        albedo_srgb: formats[0] == RGBA8_UNORM_SRGB,
        size: [desc.Width as u32, desc.Height],
        frame: crate::frame::current(),
    };
    let mut slot = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        tracing::info!(
            size = ?seen.size,
            depth = formats[8],
            ?formats,
            frame = seen.frame,
            "DLSS Ray Reconstruction: the title's G-buffer found (its guides come from it)"
        );
    }
    *slot = Some(seen);
}

/// The G-buffer targets the guides come from.
#[derive(Clone, Copy, Debug)]
pub struct Guides {
    /// Title resources: albedo, normals with smoothness, specular.
    pub targets: [usize; 3],
    /// The albedo target was bound sRGB (read through an sRGB view).
    pub albedo_srgb: bool,
    /// The frame the G-buffer was last bound.
    pub frame: u64,
    /// Its size.
    pub size: [u32; 2],
}

impl Guides {
    /// Whether these guides can guide an upscaling at frame `now` of a
    /// `render`-sized scene; why not if they cannot.
    pub fn usable(&self, now: u64, render: [u32; 2]) -> Result<(), &'static str> {
        usable(self.frame, now, self.size, render)
    }
}

/// The guides for a `render`-sized scene; why not if there are none.
pub fn guides(render: [u32; 2]) -> Result<Guides, &'static str> {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.as_ref().ok_or("no G-buffer bound yet")?;
    usable(seen.frame, crate::frame::current(), seen.size, render)?;
    let targets = seen.slots;
    // The title may have let a target go since (a slot is a resource noted
    // up to [`FRESH_FRAMES`] ago).
    if targets
        .iter()
        .any(|&t| !crate::resource::is_resource(t as crate::object::This))
    {
        return Err("a G-buffer target of a guide is gone");
    }
    Ok(Guides {
        targets,
        albedo_srgb: seen.albedo_srgb,
        frame: seen.frame,
        size: seen.size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's set is recognised; a wrong format in any slot, a seventh
    /// target, a missing depth or a set of another pass is not.
    #[test]
    fn the_gbuffer_is_recognised() {
        let mut f = [29, 28, 28, 28, 34, 28, 0, 0, 45];
        assert!(is_gbuffer(&f));
        f[0] = 28;
        assert!(is_gbuffer(&f));
        // The motion slot must be RG16F.
        f[4] = 28;
        assert!(!is_gbuffer(&f));
        f[4] = 34;
        // No depth.
        f[8] = 0;
        assert!(!is_gbuffer(&f));
        // A seventh target, RG16F last, the decals' six RGBA8, the lit
        // scene's targets: not it.
        assert!(!is_gbuffer(&[29, 28, 28, 28, 34, 28, 28, 0, 45]));
        assert!(!is_gbuffer(&[28, 28, 28, 28, 28, 34, 0, 0, 45]));
        assert!(!is_gbuffer(&[29, 28, 28, 28, 28, 28, 0, 0, 45]));
        assert!(!is_gbuffer(&[10, 42, 0, 0, 0, 0, 0, 0, 45]));
    }

    /// A G-buffer guides while fresh and large enough; an older one or one
    /// smaller than the scene does not.
    #[test]
    fn a_gbuffer_guides_while_fresh_and_large_enough() {
        assert!(usable(100, 100, [1707, 960], [1707, 960]).is_ok());
        assert!(usable(100, 100 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_ok());
        assert!(usable(100, 101 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_err());
        assert!(usable(100, 100, [1280, 720], [1707, 960]).is_err());
    }
}
