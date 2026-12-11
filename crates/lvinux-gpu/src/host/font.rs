//! The dot letters the stats panel (`panel.rs`, diagnostics builds) and the settings menu
//! (`menu.rs`, every build) are written with, and the pixels they are painted in.

use windows::Win32::Graphics::Dxgi::Common::*;

/// Seven rows of five dots, the leftmost the highest bit.
#[rustfmt::skip]
#[allow(unreachable_patterns, clippy::match_overlapping_arm)]
pub(super) const fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        b'3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        b'6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00010, 0b00100, 0b00100, 0b00100],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        b'A' => [0b00100, 0b01010, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01111],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b11001, 0b10101, 0b10011, 0b10011, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'%' => [0b11000, 0b11001, 0b00010, 0b00100, 0b01000, 0b10011, 0b00011],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        // For the settings menu (menu.rs).
        b'>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        b'<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        b'*' => [0, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0],
        b':' => [0, 0b01100, 0b01100, 0, 0b01100, 0b01100, 0],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        b'=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        b'(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        b')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        b'+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        b',' => [0, 0, 0, 0, 0b01100, 0b00100, 0b01000],
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b' ' => [0; 7],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

/// The bytes of a black and a white pixel of a swap chain's format. On a PQ
/// (HDR10) present, a 10-bit white is the interface's paper white (read per
/// present from `host::hdr_paper`), not the SDR maximum (10,000 nits). On an
/// scRGB (FP16) present, a half white is the paper white in scRGB's own
/// units — 1.0 is only 80 nits, so an interface drawn at 1.0 sat at a third
/// of the desktop's SDR white (`LVINUX_COMPOSE_SCRGB`, on unless `0`;
/// `compose.rs`'s mode 3 lifts the SDR interface the same way).
pub(super) fn colours(format: DXGI_FORMAT) -> Option<[&'static [u8]; 2]> {
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => [&[0, 0, 0, 0xFF], &[0xFF; 4]],
        DXGI_FORMAT_R10G10B10A2_UNORM => match crate::host::hdr_paper() {
            Some(paper) => pq_colours(paper),
            None => [&[0, 0, 0, 0xC0], &[0xFF; 4]],
        },
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            if crate::toggled!("LVINUX_COMPOSE_SCRGB") {
                scrgb_colours(crate::host::hdr::paper_white())
            } else {
                const BLACK: [u8; 8] = [0; 8];
                const WHITE: [u8; 8] = [0, 0x3C, 0, 0x3C, 0, 0x3C, 0, 0x3C];
                [&BLACK, &WHITE]
            }
        }
        _ => return None,
    })
}

/// An 8-bit interface code as linear light, by one of the two curves the
/// chain has used for it: the composer's gamma 2.2
/// ([`crate::compose::interface_linear`], `LVINUX_GLYPH_GAMMA22` on unless
/// `0`) or the exact sRGB EOTF the first HDR build shipped. The two differ
/// by ~5-7% below mid-grey; the composer lifts the title's HUD with 2.2, so
/// the glyphs decode with 2.2 or the menu's greys and the title's own HUD
/// greys at the same code land on different light.
fn glyph_linear(value: f64, gamma22: bool) -> f64 {
    if gamma22 {
        crate::compose::interface_linear(value)
    } else if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// The R10G10B10A2 word of an 8-bit interface colour at `paper_nits` paper
/// white, for an HDR10 (PQ) back buffer: black stays code 0, white becomes
/// `PQ(paper)` rather than code 1023 (10,000 nits).
pub(super) fn pq_word(rgb: [u8; 3], paper_nits: f32) -> u32 {
    let paper = if paper_nits.is_finite() { paper_nits.clamp(1.0, 10000.0) } else { 203.0 };
    let gamma22 = crate::toggled!("LVINUX_GLYPH_GAMMA22");
    let channel = |c: u8| -> u32 {
        let linear = glyph_linear(f64::from(c) / 255.0, gamma22);
        (crate::compose::linear_to_pq(linear * f64::from(paper) / 10000.0) * 1023.0).round() as u32
    };
    channel(rgb[0]) | channel(rgb[1]) << 10 | channel(rgb[2]) << 20 | 3 << 30
}

/// The black and white words [`colours`] hands a PQ (HDR10) present. Paper
/// white is read once per process (`host::hdr::paper_white`), so the pair is
/// made once and then borrowed for the rest of the run.
fn pq_colours(paper_nits: f32) -> [&'static [u8]; 2] {
    static WORDS: std::sync::OnceLock<[[u8; 4]; 2]> = std::sync::OnceLock::new();
    let words = WORDS.get_or_init(|| {
        [pq_word([0; 3], paper_nits).to_le_bytes(), pq_word([255; 3], paper_nits).to_le_bytes()]
    });
    [&words[0], &words[1]]
}

/// The black and white pixels [`colours`] hands an scRGB (FP16) present:
/// white is the interface's paper white in scRGB's units (`paper / 80`, so
/// 2.5375 at 203 nits and 3.25 at 260), black stays 0, and the alpha stays
/// 1.0 (scRGB alpha is coverage, not light). Made once, as [`pq_colours`].
fn scrgb_colours(paper_nits: f32) -> [&'static [u8]; 2] {
    static WORDS: std::sync::OnceLock<[[u8; 8]; 2]> = std::sync::OnceLock::new();
    let words = WORDS.get_or_init(|| {
        let paper = if paper_nits.is_finite() { paper_nits.clamp(80.0, 500.0) } else { 203.0 };
        let white = half_bits(paper / 80.0).to_le_bytes();
        let one = 0x3C00u16.to_le_bytes(); // 1.0, an exact half
        [[0; 8], [white[0], white[1], white[0], white[1], white[0], white[1], one[0], one[1]]]
    });
    [&words[0], &words[1]]
}

/// `value` as an IEEE binary16 word, rounded to nearest even: the positive
/// normals this file encodes (the paper white in scRGB units, 1.0..=6.25).
/// Zero, negatives and values past half's range clamp to the ends that
/// cannot misread as a light level (0) or a NaN (the largest finite).
fn half_bits(value: f32) -> u16 {
    if value.is_nan() || value <= 0.0 {
        return 0;
    }
    let bits = value.to_bits();
    let exponent = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exponent <= 0 {
        return 0;
    }
    if exponent >= 0x1F {
        return 0x7BFF;
    }
    let mantissa = bits & 0x7F_FFFF;
    let mut half = ((exponent as u32) << 10) | (mantissa >> 13);
    let rest = mantissa & 0x1FFF;
    if rest > 0x1000 || (rest == 0x1000 && half & 1 == 1) {
        half += 1;
    }
    half as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text white is paper white in PQ, not 10,000 nits; black is black, and
    /// the word follows the paper white it is given. Sabotage: hard-code 203
    /// in `pq_word` and the 260-nit case goes red.
    #[test]
    fn paper_white_is_pq_white_and_black_is_black() {
        let white = pq_word([255; 3], 203.0);
        assert_eq!(white >> 30, 3);
        for channel in [white & 1023, (white >> 10) & 1023, (white >> 20) & 1023] {
            assert_eq!(channel, 594, "203 nits is PQ code 594");
        }
        assert_eq!(pq_word([0; 3], 203.0), 3 << 30);
        // A dimmer paper lowers the white word: 100 nits is code 520.
        assert_eq!(pq_word([255; 3], 100.0) & 1023, 520);
        // A brighter one raises it: 260 nits is code 621 (python3 ST 2084).
        assert_eq!(pq_word([255; 3], 260.0) & 1023, 621);
        assert_ne!(pq_word([255; 3], 203.0), pq_word([255; 3], 260.0));
    }

    /// scRGB white is the paper white in scRGB's units, not 1.0: 1.0 in an
    /// FP16 scRGB chain is 80 nits, which read as a third of the desktop's
    /// SDR white. Sabotage: return the old 1.0 (0x3C00) word and the first
    /// white assertion goes red; drop the `paper / 80` scale and 0x4113
    /// becomes something else.
    #[test]
    fn scrgbs_white_is_the_paper_white_in_its_units() {
        assert_eq!(half_bits(1.0), 0x3C00);
        assert_eq!(half_bits(2.5375), 0x4113, "203 nits in 80-nit units");
        assert_eq!(half_bits(3.25), 0x4280, "260 nits");
        assert_eq!(half_bits(0.0), 0, "black is 0");
        assert_eq!(half_bits(-1.0), 0);
        assert_eq!(half_bits(f32::NAN), 0, "a NaN is never a light level");
        let [black, white] = scrgb_colours(203.0);
        assert_eq!(black, &[0u8; 8][..], "black is 0");
        assert_eq!(&white[0..2], &0x4113u16.to_le_bytes()[..], "red is paper white");
        assert_eq!(&white[6..8], &0x3C00u16.to_le_bytes()[..], "alpha is coverage, not light");
        assert_ne!(&white[0..2], &0x3C00u16.to_le_bytes()[..], "white is not 1.0");
        // The pair is made once per process (`paper_white` is read once), so
        // a second call cannot re-encode a different paper: 260 nits is
        // covered above through `half_bits`, the encode the pair is made by.
    }

    /// The glyph decode is the composer's gamma 2.2, not the exact sRGB curve
    /// the first HDR build used: at 128 the two disagree by one PQ code at
    /// 203 nits (439 against 438), so a menu grey and the title's own HUD
    /// grey at the same code land on the same light. Sabotage: decode with
    /// the sRGB arm in `pq_word` and the mid-grey assertion goes red; that is
    /// what `LVINUX_GLYPH_GAMMA22=0` deliberately restores.
    #[test]
    fn the_glyph_decode_is_the_composers_gamma22() {
        assert_eq!(glyph_linear(1.0, true), 1.0);
        assert_eq!(glyph_linear(0.0, true), 0.0);
        assert_eq!(glyph_linear(f64::NAN, true), 0.0);
        assert!((glyph_linear(0.5, true) - 0.5f64.powf(2.2)).abs() < 1e-12);
        assert!((glyph_linear(0.5, false) - 0.214_041_1).abs() < 1e-6, "the old sRGB curve");
        assert_eq!(pq_word([255; 3], 203.0) & 1023, 594, "white is unchanged by the curve");
        assert_eq!(pq_word([0; 3], 203.0), 3 << 30, "black stays code 0");
        assert_eq!(pq_word([128; 3], 203.0) & 1023, 439, "mid grey follows gamma 2.2");
    }
}
