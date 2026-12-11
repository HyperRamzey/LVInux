//! The texture detail the player asked for: host copies of textures the
//! title fills begin this many levels below the title's own first view.
//!
//! A title's views start at a level its streamer chose, and the host copy
//! holds every level from that one on ([`crate::resource`] `held_only`).
//! The F1 menu's TEXTURE DETAIL item, or `LVINUX_TEXTURE_DETAIL` for the
//! next start, makes the copies begin one or two levels further down: the
//! views that asked for a copy do not read the levels above its first, and
//! the card memory they take goes with them. The title still asks for its
//! own levels and reads its own memory; only what the layer copies is cut.
//! The accounting follows the smaller copy through `levels_from(base)`:
//! `HostTexture.bytes`, `KINDS`, `HELD` and `room()` weigh what was made,
//! and `HELD` counts these copies (base above 0) with the held ones.
//!
//! A texture that cannot begin above its level 0 keeps every level: one the
//! host renders to or writes, not 2D, of more than one slice, of one level,
//! multisampled, of more than one plane, or in an XOR mode — the same gates
//! [`crate::resource`] `base_level` applies. Textures made level by level
//! (`crate::tiles`, `LVINUX_LEVELS_ON_DEMAND`) are given their levels by
//! the host one at a time and are not cut here; one line says so (run 3 had
//! them off, so the drop applied to every filled copy).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use crate::resource::ResourceDesc;

/// The levels below the title's choice host copies begin: 0 to
/// [`MOST_TEXTURE_DROP`], read at every copy the layer makes.
static TEXTURE_DROP: AtomicU32 = AtomicU32::new(0);

/// The most levels [`ask_texture_drop`] takes: two, so that a chain of four
/// levels keeps two.
const MOST_TEXTURE_DROP: u32 = 2;

/// `LVINUX_TEXTURE_DETAIL` is read once, at the first look.
static FIRST_LOOK: std::sync::Once = std::sync::Once::new();

/// Bytes of title memory kept out of host copies when they were made since
/// the start, cumulative: a copy later replaced by a finer one (the player
/// turning texture detail down again) does not subtract what the coarser one
/// avoided, so the figure is "avoided at copy time", not a current saving.
/// For [`ask_texture_drop`]'s line alone: `levels_from(base)` already makes
/// `host.bytes`, `KINDS`, `HELD` and `room()` weigh the copy that was made,
/// so accounting reads no second counter.
static NOT_COPIED: AtomicU64 = AtomicU64::new(0);

/// Counts bytes of title memory a host copy did not read for the player's
/// texture detail ([`crate::resource`]'s `hosted_with`).
pub(crate) fn note_not_copied(bytes: u64) {
    NOT_COPIED.fetch_add(bytes, Relaxed);
}

/// Bytes of title memory kept out of the host copies made since the start
/// (cumulative, "avoided at copy time": see [`NOT_COPIED`]).
pub(crate) fn not_copied() -> u64 {
    NOT_COPIED.load(Relaxed)
}

/// The player's texture detail: `levels` fewer, from the next host copy on
/// (one being made keeps its levels). [`MOST_TEXTURE_DROP`] is the most; a
/// change is logged once.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    let was = texture_drop();
    if was == levels {
        return;
    }
    TEXTURE_DROP.store(levels, Relaxed);
    tracing::info!(
        "texture detail: host copies begin {levels} level(s) below the title's choice ({} MB of title memory kept out of copies made so far)",
        not_copied() >> 20
    );
    #[cfg(windows)]
    note_tiles_not_cut();
}

/// The levels below the title's choice host copies begin at; read from
/// `LVINUX_TEXTURE_DETAIL` (0 to 2, default 0) the first time.
pub(crate) fn texture_drop() -> u32 {
    FIRST_LOOK.call_once(|| {
        let levels = std::env::var("LVINUX_TEXTURE_DETAIL")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(0)
            .min(MOST_TEXTURE_DROP);
        TEXTURE_DROP.store(levels, Relaxed);
        if levels > 0 {
            tracing::info!(
                "texture detail: host copies begin {levels} level(s) below the title's choice (LVINUX_TEXTURE_DETAIL)"
            );
        }
    });
    TEXTURE_DROP.load(Relaxed)
}

/// The level a host copy begins at for a view that starts at `first`, with
/// the player's texture detail: `drop` levels below it, but never past the
/// last level a texture has. `first` itself (and `u32::MAX`, a texture no
/// view said) for one [`droppable`] says the layer cannot cut.
pub(crate) fn dropped_first(desc: &ResourceDesc, first: u32) -> u32 {
    let drop = texture_drop();
    if drop == 0 || first == u32::MAX {
        return first;
    }
    let Some(levels) = droppable(desc) else {
        return first;
    };
    first.saturating_add(drop).min(u32::from(levels) - 1)
}

/// The levels of a texture the layer may begin a copy above level 0 at:
/// the gates of [`crate::resource`]'s `base_level`, and no others. `None`:
/// every level is the title's.
fn droppable(desc: &ResourceDesc) -> Option<u16> {
    const TEXTURE_2D: u32 = 3;
    const TARGET_DEPTH_UNORDERED: u32 = 0x7;
    if desc.dimension != TEXTURE_2D
        || desc.flags & TARGET_DEPTH_UNORDERED != 0
        || desc.depth_or_array_size != 1
        || desc.mip_levels <= 1
        || desc.sample_count > 1
    {
        return None;
    }
    let t = crate::resource::texture_layout(desc)?;
    if t.planes.len() != 1 || t.planes[0].layout.desc.swizzle.xor() {
        return None;
    }
    Some(desc.mip_levels)
}

/// Textures made level by level (`crate::tiles`) are given their levels by
/// the host one at a time: the drop cannot cut them. Said once, when the
/// player asks for one while they are on.
#[cfg(windows)]
pub(crate) fn note_tiles_not_cut() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if texture_drop() > 0 && crate::tiles::wanted() && !SAID.swap(true, Relaxed) {
        tracing::info!("texture detail: not in effect: the host gives these textures their levels on demand");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The drop is one per process: the tests that set it take this.
    static DROP: Mutex<()> = Mutex::new(());

    /// The lock, with the drop back at the title's own levels.
    fn drop_lock() -> MutexGuard<'static, ()> {
        let lock = DROP.lock().unwrap_or_else(|e| e.into_inner());
        ask_texture_drop(0);
        lock
    }

    /// A title description for the tests: `width` x `height` texels of
    /// `format` (71: BC1), one slice, one sample, no flags.
    fn texture(width: u64, height: u32, format: u32, mips: u16) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array_size: 1,
            mip_levels: mips,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        }
    }

    /// The textures run 3 filled: 256x256 BC1, twelve levels, viewed from 0.
    fn bc1_256(mips: u16) -> ResourceDesc {
        texture(256, 256, 71, mips)
    }

    /// Drop 0, 1 and 2 begin the copy at the title's levels 0, 1 and 2 (a
    /// view from level 0, as run 3's filled textures were).
    #[test]
    fn dropped_first_raises_the_base_by_one_and_two() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        for (levels, base) in [(0, 0), (1, 1), (2, 2)] {
            ask_texture_drop(levels);
            assert_eq!(
                crate::resource::base_level(&desc, dropped_first(&desc, 0)),
                base,
                "drop {levels}"
            );
        }
        ask_texture_drop(0);
    }

    /// No level beyond the last: two down from level 10 of a twelve-level
    /// chain is level 11, and two down from 11 stays 11.
    #[test]
    fn drop_clamps_at_the_last_level() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        ask_texture_drop(2);
        assert_eq!(dropped_first(&desc, 10), 11);
        assert_eq!(dropped_first(&desc, 11), 11);
        ask_texture_drop(0);
    }

    /// A title view that starts higher keeps its offset: drop 1 from level 5
    /// begins the copy at 6, not at 1. Levels 4..=11 share the tail block, so
    /// the host copy's bytes for level 6 are only readable from the tail's
    /// first level, 4.
    #[test]
    fn drop_keeps_the_titles_finer_view_relative() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        ask_texture_drop(1);
        assert_eq!(dropped_first(&desc, 5), 6);
        assert_eq!(crate::resource::base_level(&desc, dropped_first(&desc, 5)), 4);
        ask_texture_drop(0);
    }

    /// What the layer cannot cut keeps its levels: a target, a volume, a
    /// multisampled texture, a slice array, a chain of one.
    #[test]
    fn drop_does_not_touch_unfilled_or_3d_or_msaa() {
        let _drop = drop_lock();
        ask_texture_drop(2);
        let target = ResourceDesc { flags: 4, ..bc1_256(12) };
        let volume = ResourceDesc { dimension: 4, ..bc1_256(12) };
        let msaa = ResourceDesc { sample_count: 4, ..bc1_256(12) };
        let slices = ResourceDesc { depth_or_array_size: 6, ..bc1_256(12) };
        let one = bc1_256(1);
        for desc in [target, volume, msaa, slices, one] {
            assert_eq!(dropped_first(&desc, 0), 0, "{desc:?}");
        }
        ask_texture_drop(0);
    }

    /// The most the player may ask: two levels.
    #[test]
    fn ask_texture_drop_clamps_to_two_levels() {
        let _drop = drop_lock();
        ask_texture_drop(3);
        assert_eq!(texture_drop(), 2);
        ask_texture_drop(0);
        assert_eq!(texture_drop(), 0);
    }

    /// The not-copied counter adds what it is given: the line's number alone
    /// (`levels_from` is what the accounting reads).
    #[test]
    fn not_copied_adds_what_the_copies_did_not_read() {
        let before = not_copied();
        note_not_copied(1 << 20);
        assert_eq!(not_copied(), before + (1 << 20));
    }

    /// A view from a level the drop took out is uploaded from the copy's own
    /// first level: `texture.rs` `staging` clamps at `copy.base`.
    #[test]
    fn staging_first_is_never_below_copy_base() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        let layout = crate::resource::texture_layout(&desc).expect("BC1 256x256 has a console layout");
        let layout = &layout.planes[0].layout;
        ask_texture_drop(1);
        let base = crate::resource::base_level(&desc, dropped_first(&desc, 0));
        assert_eq!(base, 1);
        for first in 0..=15u32 {
            let upload = crate::resource::read_from(layout, first).max(base).min(11);
            assert!(
                upload >= base,
                "a view from {first} uploads from {upload}, below the copy's {base}"
            );
        }
        ask_texture_drop(0);
    }
}
