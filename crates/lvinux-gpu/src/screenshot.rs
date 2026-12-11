//! Screenshots the title asks for (`XAppCaptureTakeScreenshot`, in
//! `lvinux_hle`): the next frame the host presents is copied into a
//! read-back buffer on its present list, which then runs at once, and its
//! rows are saved as a PNG at the path asked for, on a thread of their own.
//!
//! Also what the diagnostics captures (`capture`) read frames back and
//! write PNG files with.
//!
//! shortcut: the frame after the call, not the one on screen at the call
//! (a flip-model back buffer holds nothing once presented); the title's
//! next frame is what it drew for the photo, give or take its interface.

use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

static PENDING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Asks for the next presented frame to be saved as a PNG at `path`.
pub fn request(path: PathBuf) {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(path);
}

/// Where the frame being presented now is to be saved, if a screenshot is
/// asked for (one per frame).
pub(crate) fn take() -> Option<PathBuf> {
    // The present starting now has not composed yet: a frame read back with
    // no composer (a whole-plane copy) keeps the Float16 curve
    // ([`crate::compose::forget_composed_space`]).
    crate::compose::forget_composed_space();
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    (!pending.is_empty()).then(|| pending.remove(0))
}

/// Records a copy of subresource `sub` of `texture` (in the copy-source
/// state) into a new read-back buffer on `list`: the buffer and the rows'
/// footprint.
pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    sub: u32,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: a live texture; outputs for one subresource.
    unsafe {
        let desc = texture.GetDesc();
        device.GetCopyableFootprints(
            &desc,
            sub,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: sub,
            },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        Some((buffer, footprint))
    }
}

/// Saves the frame read back into `buffer` (its copy has run) as an RGB PNG
/// at `path`: the rows are copied out here, encoded and written on a thread
/// of their own. 8-bit RGBA and BGRA, 10-bit RGB, and 16-bit float (scRGB)
/// frames; others are logged and not saved.
pub(crate) fn save(
    path: PathBuf,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let f = footprint.Footprint;
    let (width, height, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    let Some(kind) = Kind::of(f.Format) else {
        tracing::warn!(
            format = f.Format.0,
            "screenshot not saved: no photo conversion for this frame's format (8-bit, 10-bit PQ or 16-bit float)"
        );
        return;
    };
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy has run (the present list was waited for); the
    // mapping spans the footprint's rows. The slice stops at the last row's
    // unpadded end ([`read_len`]), never at `pitch * height`: the pitch is
    // 256-aligned, so a shorter row would make that longer slice run past
    // the buffer `GetCopyableFootprints` sized (the clamp is belt and
    // braces: `read_len` is already at most that size).
    let rows = unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            tracing::warn!("screenshot not saved: the read-back buffer did not map");
            return;
        }
        let len = read_len(width, height, pitch, kind).min(buffer.GetDesc().Width as usize);
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), len).to_vec();
        buffer.Unmap(0, None);
        rows
    };
    // The colour space of the present this frame was read back from; asked
    // here, on the present's thread, before the save is handed to its own.
    let hdr = crate::host::hdr_paper().is_some();
    // How a Float16 frame's values read: scRGB's linear light only when the
    // last composed frame carried scRGB's word; an SDR-worded plane in the
    // half-float fallback chain holds gamma-coded values. No composed frame
    // this present (a whole-plane copy) keeps the curve, as before.
    let linear = crate::compose::composed_space() != crate::compose::FRAME_CODED;
    // The encoder has a named thread of its own; a spawn failure (no thread,
    // not a bad frame) loses the file, not the frame, so it is logged rather
    // than panicking the present.
    if let Err(e) = std::thread::Builder::new().name("screenshot".into()).spawn(move || {
        let png = encode_png(
            width as u32,
            height as u32,
            // An HDR (PQ) readback is tone-mapped.
            &filtered_rgb(kind, hdr, linear, width, height, pitch, &rows),
        );
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, png));
        match written {
            Ok(()) => tracing::info!(path = %path.display(), width, height, "screenshot saved"),
            Err(e) => tracing::warn!(error = %e, path = %path.display(), "screenshot not saved"),
        }
    }) {
        tracing::warn!(error = %e, "screenshot not saved: its thread was not made");
    }
}

/// The pixel layouts [`save`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Rgba8,
    Bgra8,
    Rgb10A2,
    /// `R16G16B16A16` float: scRGB's linear light, 1.0 = 80 nits, or the
    /// gamma-coded values the composer wrote when the chain is the SDR
    /// fallback (`save` reads which).
    Float16,
}

impl Kind {
    /// The layout `format` reads as. The read-back footprint carries the
    /// texture's own format: a whole-plane present is read from the title's
    /// texture (`host.rs`), whose format can be the typeless member of any
    /// family the present path supports (`host::swap_format`). The 8- and
    /// 10-bit families' UNORM, SNORM, UINT and SINT members carry the same
    /// bytes as their family's display type; the 16-bit family is only read
    /// as float, so its UNORM/SNORM/UINT/SINT members are refused (their
    /// bytes are not half floats).
    fn of(format: DXGI_FORMAT) -> Option<Kind> {
        Some(match format {
            DXGI_FORMAT_R8G8B8A8_TYPELESS
            | DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SNORM
            | DXGI_FORMAT_R8G8B8A8_SINT => Kind::Rgba8,
            DXGI_FORMAT_B8G8R8A8_TYPELESS
            | DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => Kind::Bgra8,
            DXGI_FORMAT_R10G10B10A2_TYPELESS
            | DXGI_FORMAT_R10G10B10A2_UNORM
            | DXGI_FORMAT_R10G10B10A2_UINT => Kind::Rgb10A2,
            DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Kind::Float16,
            _ => return None,
        })
    }

    /// The bytes one pixel of this layout takes.
    fn bytes(self) -> usize {
        match self {
            Kind::Rgba8 | Kind::Bgra8 | Kind::Rgb10A2 => 4,
            Kind::Float16 => 8,
        }
    }
}

/// The bytes a read-back buffer's rows occupy: the last row ends at
/// `pTotalBytes = RowPitch * (rows - 1) + the unpadded row`
/// (`GetCopyableFootprints`), not at `RowPitch * rows` — the pitch is
/// 256-aligned, so a row narrower than it leaves the longer slice past the
/// end of the buffer.
fn read_len(width: usize, height: usize, pitch: usize, kind: Kind) -> usize {
    pitch * height.saturating_sub(1) + width * kind.bytes()
}

/// ST 2084 code (0 to 1) to linear nits.
fn pq_to_nits(q: f32) -> f32 {
    (crate::compose::pq_to_linear(f64::from(q)) * 10000.0) as f32
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = if c.is_finite() { c.clamp(0.0, 1.0) } else { 0.0 };
    let s = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Reinhard over linear light already scaled to SDR paper white, then sRGB.
fn tonemap_reinhard_srgb(linear_sdr_scaled: f32) -> u8 {
    let x = if linear_sdr_scaled.is_finite() { linear_sdr_scaled.max(0.0) } else { 0.0 };
    linear_to_srgb_u8(x / (1.0 + x))
}

/// A PQ (BT.2020) 10-bit colour to 8-bit sRGB for a viewable photo:
/// PQ to linear nits, BT.2020 to BT.709 (the composer's inverse matrix),
/// BT.2408's paper white, Reinhard.
fn pq_rgb_to_srgb(r: u32, g: u32, b: u32) -> [u8; 3] {
    let (r, g, b) = (pq_to_nits(r as f32 / 1023.0), pq_to_nits(g as f32 / 1023.0), pq_to_nits(b as f32 / 1023.0));
    // The composer's refused-chain mode decodes PQ with the same matrix and
    // white, so the photo of a refused PQ chain matches what it presents.
    let m = crate::compose::P2020_TO_P709.map(|row| row.map(|v| v as f32));
    m.map(|row| {
        tonemap_reinhard_srgb((row[0] * r + row[1] * g + row[2] * b).max(0.0) / crate::compose::SDR_WHITE_NITS)
    })
}

/// scRGB (linear, 1.0 = 80 nits) to 8-bit sRGB at a 203-nit paper white:
/// [`Kind::Float16`]'s conversion. A float scene the composer drew into an
/// SDR chain's half-float back buffer is given the same curve.
fn scrgb_to_srgb(r: f32, g: f32, b: f32) -> [u8; 3] {
    const SCRGB_SCALE: f32 = 80.0 / 203.0;
    [r, g, b].map(|c| tonemap_reinhard_srgb(if c.is_finite() { c * SCRGB_SCALE } else { 0.0 }))
}

/// A gamma-coded 0..1 value in a float back buffer to 8 bits: scale, round,
/// clamp — byte-faithful to the 8-bit path (1.0 is 255, 0.5 is 128, 16/255
/// is 16). NaN and out-of-range values have defined ends.
fn coded_to_u8(c: f32) -> u8 {
    let c = if c.is_finite() { c.clamp(0.0, 1.0) } else { 0.0 };
    (c * 255.0).round() as u8
}

/// IEEE 754 binary16 bits to f32, subnormals, infinity and NaN included.
fn half_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exponent = u32::from(bits >> 10 & 0x1f);
    let mantissa = u32::from(bits & 0x3ff);
    let value = match exponent {
        // Subnormal: mantissa * 2^-24.
        0 => (mantissa as f32) * 2f32.powi(-24),
        0x1f if mantissa == 0 => f32::INFINITY,
        0x1f => f32::NAN,
        _ => f32::from_bits(((exponent + 112) << 23) | (mantissa << 13)),
    };
    f32::from_bits(sign | value.to_bits())
}

/// PNG scanlines of 8-bit RGB (filter byte 0, then the pixels) from rows of
/// pixels `pitch` bytes apart. With `hdr`, a 10-bit frame is read as PQ and
/// tone-mapped; without it, its codes are shown scaled as before. With
/// `linear`, a 16-bit float frame is scRGB's linear light (the curve);
/// without it (an SDR-worded plane composed into the half-float fallback
/// chain), its values are gamma-coded 0..1 and scale to 8 bits.
fn filtered_rgb(kind: Kind, hdr: bool, linear: bool, width: usize, height: usize, pitch: usize, rows: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 3 + 1) * height);
    let bpp = kind.bytes();
    for y in 0..height {
        raw.push(0);
        for p in rows[y * pitch..][..width * bpp].chunks_exact(bpp) {
            match kind {
                Kind::Rgba8 => raw.extend_from_slice(&p[..3]),
                Kind::Bgra8 => raw.extend([p[2], p[1], p[0]]),
                Kind::Rgb10A2 => {
                    let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                    if hdr {
                        raw.extend(pq_rgb_to_srgb(v & 0x3ff, v >> 10 & 0x3ff, v >> 20 & 0x3ff));
                    } else {
                        // 10 bits to 8 rounds; a floor would bias every dark
                        // code down by up to one.
                        raw.extend([0, 10, 20].map(|shift| {
                            let code = v >> shift & 0x3ff;
                            ((code * 255 + 511) / 1023) as u8
                        }));
                    }
                }
                Kind::Float16 => {
                    let half = |at: usize| half_to_f32(u16::from_le_bytes([p[at], p[at + 1]]));
                    if linear {
                        raw.extend(scrgb_to_srgb(half(0), half(2), half(4)));
                    } else {
                        // The composer wrote gamma-coded values into the
                        // float back buffer: scale them to 8 bits exactly as
                        // the 8-bit path does (1.0 is 255, 0.5 is 128).
                        raw.extend([half(0), half(2), half(4)].map(coded_to_u8));
                    }
                }
            }
        }
    }
    raw
}

/// A PNG of `w * h` pixels of 8-bit RGB from its scanlines `raw` (each row
/// behind its filter byte).
pub(crate) fn encode_png(w: u32, h: u32, raw: &[u8]) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(w.to_be_bytes());
    header.extend(h.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(&mut png, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, rc) = zlib_rs::compress_slice(&mut compressed, raw, zlib_rs::DeflateConfig::new(3));
    debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    chunk(&mut png, b"IDAT", idat);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Requests are served one per frame, in order.
    #[test]
    fn requests_are_taken_in_order_one_at_a_time() {
        // (Other tests do not ask for screenshots.)
        assert_eq!(take(), None);
        request(PathBuf::from("a.png"));
        request(PathBuf::from("b.png"));
        assert_eq!(take(), Some(PathBuf::from("a.png")));
        assert_eq!(take(), Some(PathBuf::from("b.png")));
        assert_eq!(take(), None);
    }

    /// Each layout comes out as RGB, rows past the width and pitch padding
    /// left out.
    #[test]
    fn pixels_become_rgb_scanlines() {
        let pitch = 12;
        let mut rows = vec![0xee; pitch * 2];
        rows[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        rows[pitch..pitch + 8].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(
            filtered_rgb(Kind::Rgba8, false, false, 2, 2, pitch, &rows),
            [0, 1, 2, 3, 5, 6, 7, 0, 9, 10, 11, 13, 14, 15]
        );
        assert_eq!(
            filtered_rgb(Kind::Bgra8, false, false, 2, 1, pitch, &rows),
            [0, 3, 2, 1, 7, 6, 5]
        );
        // 10-bit: red 0x3ff, green 0x200, blue 0.
        let v: u32 = 0x3ff | 0x200 << 10;
        assert_eq!(
            filtered_rgb(Kind::Rgb10A2, false, false, 1, 1, 4, &v.to_le_bytes()),
            [0, 255, 128, 0]
        );
        // 10-bit SDR rounds to 8: code 3 is 1, not the 0 a floor gives.
        let v: u32 = 3 | 3 << 10 | 3 << 20;
        assert_eq!(
            filtered_rgb(Kind::Rgb10A2, false, false, 1, 1, 4, &v.to_le_bytes()),
            [0, 1, 1, 1]
        );
    }

    /// The read-back footprint carries the texture's own format, so every
    /// member of the families the present path supports maps to its layout —
    /// typeless included, which is the case a whole-plane present reads
    /// directly from the title's texture. Sabotage: drop the typeless arms
    /// (27, 90, 23) and a title presenting one goes unsaved again.
    #[test]
    fn every_present_family_reads_back() {
        for format in [
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_R8G8B8A8_UINT,
            DXGI_FORMAT_R8G8B8A8_SNORM,
            DXGI_FORMAT_R8G8B8A8_SINT,
        ] {
            assert_eq!(Kind::of(format), Some(Kind::Rgba8), "{format:?}");
        }
        for format in [
            DXGI_FORMAT_B8G8R8A8_TYPELESS,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        ] {
            assert_eq!(Kind::of(format), Some(Kind::Bgra8), "{format:?}");
        }
        for format in [
            DXGI_FORMAT_R10G10B10A2_TYPELESS,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R10G10B10A2_UINT,
        ] {
            assert_eq!(Kind::of(format), Some(Kind::Rgb10A2), "{format:?}");
        }
        for format in [DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_R16G16B16A16_FLOAT] {
            assert_eq!(Kind::of(format), Some(Kind::Float16), "{format:?}");
        }
        // The 16-bit family's integer members are not half floats.
        for format in [
            DXGI_FORMAT_R16G16B16A16_UNORM,
            DXGI_FORMAT_R16G16B16A16_UINT,
            DXGI_FORMAT_R16G16B16A16_SNORM,
            DXGI_FORMAT_R16G16B16A16_SINT,
        ] {
            assert_eq!(Kind::of(format), None, "{format:?}");
        }
        assert_eq!(Kind::of(DXGI_FORMAT_R32G32B32A32_FLOAT), None);
    }

    /// Half bits decode as IEEE 754 binary16: the float frame's pixels.
    #[test]
    fn halves_decode() {
        for (bits, want) in [
            (0x3c00u16, 1.0f32),
            (0x3800, 0.5),
            (0x3400, 0.25),
            (0xbc00, -1.0),
            (0xc000, -2.0),
            (0x0000, 0.0),
            (0x0001, 2f32.powi(-24)),
            (0x7bff, 65504.0),
        ] {
            assert_eq!(half_to_f32(bits), want, "{bits:#06x}");
        }
        assert!(half_to_f32(0x7c00).is_infinite() && half_to_f32(0x7c00) > 0.0);
        assert!(half_to_f32(0x7e00).is_nan());
    }

    /// A 16-bit float frame (scRGB: 1.0 = 80 nits) becomes the same 203-nit
    /// photo as the rest: the half decoder feeds `scrgb_to_srgb`, and NaN,
    /// infinity and negative light go to black. Sabotage: change the scRGB
    /// scale in `scrgb_to_srgb` (80/203 to 1) and the pixel goes red.
    #[test]
    fn a_float_frame_is_tonemapped_for_the_photo() {
        // Two pixels: (1.0, 0.5, 0.25) and (NaN, -1.0, +inf).
        let mut row = Vec::new();
        for bits in [0x3c00u16, 0x3800, 0x3400, 0, 0x7e00, 0xbc00, 0x7c00, 0] {
            row.extend(bits.to_le_bytes());
        }
        assert_eq!(
            filtered_rgb(Kind::Float16, false, true, 2, 1, 16, &row),
            [0, 145, 113, 84, 0, 0, 0]
        );
    }

    /// An SDR-worded plane composed into the half-float fallback chain (the
    /// `X8` family, 88/92/93) holds gamma-coded values, not scRGB light:
    /// they scale to 8 bits exactly as the 8-bit path does — 1.0 is 255,
    /// 0.5 is 128, 16/255 is 16 — and NaN, infinity and negative values go
    /// to black. Sabotage: ignore the SDR gate and the same primaries become
    /// the scRGB curve's 145/113/43.
    #[test]
    fn an_sdr_frame_in_a_float_buffer_scales_not_tones() {
        // Two pixels: (1.0, 0.5, 16/255) and (NaN, -1.0, +inf).
        let mut row = Vec::new();
        for bits in [0x3c00u16, 0x3800, 0x2c04, 0, 0x7e00, 0xbc00, 0x7c00, 0] {
            row.extend(bits.to_le_bytes());
        }
        assert_eq!(
            filtered_rgb(Kind::Float16, false, false, 2, 1, 16, &row),
            [0, 255, 128, 16, 0, 0, 0]
        );
    }

    /// The slice a read-back exposes stops at the last row's unpadded end
    /// (`pTotalBytes`), not at `pitch * height`: the pitch is 256-aligned,
    /// so on a row narrower than it the old slice ran past the buffer (a
    /// measured 210x210 BGRA8 resource is 214856 bytes = 1024*209 + 840,
    /// while 1024*210 is 215040). Sabotage: return `pitch * height` and the
    /// padded widths over-run.
    #[test]
    fn the_read_back_slice_ends_at_the_last_row() {
        for (width, height, pitch, kind, row) in [
            (210, 210, 1024, Kind::Bgra8, 840),
            (1366, 768, 5632, Kind::Rgba8, 5464),
            (3440, 1440, 13824, Kind::Rgba8, 13760),
            (1920, 1080, 7680, Kind::Rgba8, 7680),
            (1920, 1080, 15360, Kind::Float16, 15360),
        ] {
            let len = read_len(width, height, pitch, kind);
            assert_eq!(len, pitch * (height - 1) + row, "{width}x{height}");
            if pitch > row {
                assert!(
                    len < pitch * height,
                    "{width}x{height}: the old pitch*height slice over-ran the buffer by {}",
                    pitch * height - len
                );
            } else {
                assert_eq!(len, pitch * height, "{width}x{height}: an aligned row has no padding");
            }
        }
    }

    /// A PQ frame becomes a viewable SDR photo: 203 nits is paper white,
    /// 10,000 nits stays below clipping, black stays black; scRGB's 1.0 is
    /// 80 nits before the same Reinhard curve. Sabotage: skip the PQ
    /// tonemap (`if hdr` -> `if false`) and the paper and peak cases go red;
    /// read the frame's bytes as SDR unconditionally and they go red too.
    #[test]
    fn a_pq_frame_is_tonemapped_for_the_photo() {
        // 203 nits in every channel is PQ code 594.
        let paper: u32 = 594 | 594 << 10 | 594 << 20 | 3 << 30;
        assert_eq!(filtered_rgb(Kind::Rgb10A2, true, false, 1, 1, 4, &paper.to_le_bytes()), [0, 188, 187, 187]);
        // The top of the PQ range still has headroom after Reinhard.
        let peak: u32 = 0x3ff | 0x3ff << 10 | 0x3ff << 20;
        assert_eq!(filtered_rgb(Kind::Rgb10A2, true, false, 1, 1, 4, &peak.to_le_bytes()), [0, 253, 253, 253]);
        // Black (alpha 3) has no colour.
        assert_eq!(filtered_rgb(Kind::Rgb10A2, true, false, 1, 1, 4, &(3u32 << 30).to_le_bytes()), [0, 0, 0, 0]);
        // scRGB: 1.0 = 80 nits, 0.5 = 40 nits, at a 203-nit paper white.
        assert_eq!(scrgb_to_srgb(1.0, 1.0, 1.0), [145; 3]);
        assert_eq!(scrgb_to_srgb(0.5, 0.5, 0.5), [113; 3]);
        assert_eq!(scrgb_to_srgb(f32::NAN, -1.0, 2.0), [0, 0, 177]);
    }

    /// A PNG's structure: signature, IHDR of the size, a CRC that a
    /// standard CRC-32 check value confirms, and the trailer.
    #[test]
    fn png_files_have_their_structure() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b"IEND"), 0xae42_6082, "the PNG check value");
        let png = encode_png(2, 1, &[0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..24], &[0, 0, 0, 2, 0, 0, 0, 1]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }
}
