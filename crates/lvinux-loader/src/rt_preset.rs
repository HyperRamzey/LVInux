//! Ray-tracing / global-illumination preset tuning (`LVINUX_RT_PRESET`, off by default:
//! a visual-quality trade, and its effect on the frame is unmeasured until an A/B run).
//!
//! In `game_scarlett_master.exe` (1.0.2.1, the build whose BLAKE3 is `lvinux_game`'s
//! known retail constant, `b99f876b…`) the title's `globalIlluminationQuality` (live value
//! `1` on Series X) indexes a table of four 256-byte GI presets at image offset
//! `+0x6b4d760`; Series X runs the entry at `+0x6b4d860` (getter `+0x5451e10`). The
//! field meanings were established against the same build (`docs/roadmap.md`, R0a):
//!
//! - `+0x00` (`u32`): 32, the probe tile width (`32x32`);
//! - `+0x04` (`u32`): probe layers per tile, `4` stock;
//! - `+0x08` (`f32`): the ScreenProbe ray-count multiplier, `1.0` stock;
//! - `+0x20/+0x24/+0x28` (`u32`): RT VBuffer / Reflection / Alpha resolution divisor
//!   shifts, `1` (half-res) stock;
//! - `+0x40` (`u32`): the GI ray/probe budget, `24` stock;
//! - `+0x50..+0x5c` (`[f32; 4]`): glossy reflection roughness cutoff,
//!   `0.3, 0.4, 0.3, 0.3` stock;
//! - `+0xbc..=+0xc0` (`[u8; 5]`): GI pass/feature flags, all `1` stock;
//! - `+0xdc/+0xe0/+0xe4` (`f32`): far trace distances, `50.0` stock (not fp16: the
//!   stock bytes `00 00 48 42` are 50.0f32);
//! - `+0xf8` (`u32`): the GI cache capacity tier, `5` stock.
//!
//! Nothing here embeds the title's bytes. The pinned entry is verified by a composite of
//! its documented scalars ([`SIGNATURE`]) before anything is written, the 256-byte
//! payload is reported by length and BLAKE3 only, and only the documented field offsets
//! are written (`compare-then-write`: each field's stock value is checked first).
//!
//! Profiles (`LVINUX_RT_PRESET=balanced|performance`):
//!
//! - `balanced`: screens probes per tile and the GI budget are halved (`+0x04` 4 -> 2,
//!   `+0x40` 24 -> 12), ScreenProbe rays are halved (`+0x08` 1.0 -> 0.5), the glossy
//!   cutoff is tightened to `0.2, 0.3, 0.2, 0.2`, and trace distances are trimmed to
//!   `35.0`.
//! - `performance`: the same `+0x04`/`+0x40` halving, rays cut to `0.35`, VBuffer /
//!   Reflection / Alpha dropped to quarter-res (`+0x20/+0x24/+0x28` 1 -> 2), the GI
//!   feature flags cleared (`+0xbc..=+0xc0` 1 -> 0), far trace distances zeroed, and the
//!   cache tier taken to `3` (`+0xf8` 5 -> 3).
//!
//! The performance profile's glossy and specular roughness ramps are deliberately left
//! at their stock values: the roadmap names them only by name, not by offset and value,
//! so only fields the roadmap pins are touched.
//!
//! `LVINUX_RT_PRESET_SCAN=1` is discovery: it walks the mapped image's `.data` (taken
//! from the image's own section table), logs every 4-byte aligned RVA whose 256 bytes
//! match the signature (RVA, length, BLAKE3) and changes nothing by itself. Combined
//! with a profile it requires the scan to find exactly one hit, at the pinned entry,
//! before any write.

/// Image offset of the four-entry GI preset table (`globalIlluminationQuality` indexes it).
pub const PRESET_TABLE: usize = 0x6b4d760;
/// Image offset of the entry `globalIlluminationQuality = 1` selects (Series X's live one).
pub const PRESET_AT: usize = 0x6b4d860;
/// Size of one preset entry in bytes.
pub const PRESET_LEN: usize = 256;
/// Entries in the table.
pub const PRESETS: usize = 4;

/// What `LVINUX_RT_PRESET` (or `LVINUX_RT_PRESET_SCAN=1` alone) asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Balanced,
    Performance,
    /// Discovery only: walk `.data`, log the signature's hits, write nothing.
    Scan,
}

impl Which {
    pub fn name(self) -> &'static str {
        match self {
            Which::Balanced => "balanced",
            Which::Performance => "performance",
            Which::Scan => "scan",
        }
    }

    /// The writes this profile makes; `Scan` writes none.
    fn changes(self) -> &'static [Change] {
        match self {
            Which::Balanced => BALANCED,
            Which::Performance => PERFORMANCE,
            Which::Scan => &[],
        }
    }
}

/// Parses `LVINUX_RT_PRESET`: `balanced`/`1`, `performance`/`perf`/`2`, `scan`/`3`;
/// anything else (unset, `0`, `off`, `stock`, a typo) is `None` and nothing happens.
pub fn parse(set: Option<&str>) -> Option<Which> {
    match set.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("balanced" | "1") => Some(Which::Balanced),
        Some("performance" | "perf" | "2") => Some(Which::Performance),
        Some("scan" | "3") => Some(Which::Scan),
        _ => None,
    }
}

/// The profile `LVINUX_RT_PRESET` asks for, or discovery when only
/// `LVINUX_RT_PRESET_SCAN=1` is set.
pub fn asked() -> Option<Which> {
    if let Some(which) = parse(std::env::var("LVINUX_RT_PRESET").ok().as_deref()) {
        return Some(which);
    }
    (std::env::var("LVINUX_RT_PRESET_SCAN").as_deref() == Ok("1")).then_some(Which::Scan)
}

/// One documented field: where, the stock value compared before writing, and the value
/// the profile puts there.
#[derive(Clone, Copy)]
struct Change {
    at: usize,
    was: Value,
    now: Value,
}

/// A documented field's value. Floats are the title's single-precision ones; `Flags` is
/// the five-byte run at `+0xbc`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    U32(u32),
    F32(f32),
    Flags([u8; 5]),
}

impl Value {
    /// Whether the entry holds this value at `at` (floats compared by bits, exactly).
    fn matches(self, entry: &[u8], at: usize) -> bool {
        match self {
            Value::U32(v) => u32_at(entry, at) == v,
            Value::F32(v) => f32_at(entry, at).to_bits() == v.to_bits(),
            Value::Flags(v) => flags_at(entry, at) == v,
        }
    }

    fn write(self, entry: &mut [u8], at: usize) {
        match self {
            Value::U32(v) => put_u32(entry, at, v),
            Value::F32(v) => put_f32(entry, at, v),
            Value::Flags(v) => put_flags(entry, at, v),
        }
    }

    fn len(self) -> usize {
        match self {
            Value::U32(_) | Value::F32(_) => 4,
            Value::Flags(_) => 5,
        }
    }

    /// For the log: the value itself, never raw preset bytes.
    #[cfg(windows)]
    fn show(self) -> String {
        match self {
            Value::U32(v) => v.to_string(),
            Value::F32(v) => format!("{v}"),
            Value::Flags(v) => format!("{v:?}"),
        }
    }
}

/// The stock entry's documented scalars: the composite signature. Every one must hold
/// at the pinned entry before a profile is written.
const SIGNATURE: &[(usize, Value)] = &[
    (0x00, Value::U32(32)),
    (0x04, Value::U32(4)),
    (0x08, Value::F32(1.0)),
    (0x20, Value::U32(1)),
    (0x24, Value::U32(1)),
    (0x28, Value::U32(1)),
    (0x40, Value::U32(24)),
    (0x50, Value::F32(0.3)),
    (0x54, Value::F32(0.4)),
    (0xbc, Value::Flags([1; 5])),
    (0xdc, Value::F32(50.0)),
    (0xe0, Value::F32(50.0)),
    (0xe4, Value::F32(50.0)),
    (0xf8, Value::U32(5)),
];

/// Both profiles halve the probe layers per tile (`+0x04`) and the GI budget (`+0x40`).
const BALANCED: &[Change] = &[
    Change { at: 0x04, was: Value::U32(4), now: Value::U32(2) },
    Change { at: 0x08, was: Value::F32(1.0), now: Value::F32(0.5) },
    Change { at: 0x40, was: Value::U32(24), now: Value::U32(12) },
    Change { at: 0x50, was: Value::F32(0.3), now: Value::F32(0.2) },
    Change { at: 0x54, was: Value::F32(0.4), now: Value::F32(0.3) },
    Change { at: 0x58, was: Value::F32(0.3), now: Value::F32(0.2) },
    Change { at: 0x5c, was: Value::F32(0.3), now: Value::F32(0.2) },
    Change { at: 0xdc, was: Value::F32(50.0), now: Value::F32(35.0) },
    Change { at: 0xe0, was: Value::F32(50.0), now: Value::F32(35.0) },
    Change { at: 0xe4, was: Value::F32(50.0), now: Value::F32(35.0) },
];

/// The performance profile: everything `balanced`'s `+0x04`/`+0x08`/`+0x40` does, plus
/// quarter-res RT targets, cleared feature flags, zeroed trace distances and the smaller
/// cache tier. The glossy/specular ramps stay stock (the roadmap names no offsets/values).
const PERFORMANCE: &[Change] = &[
    Change { at: 0x04, was: Value::U32(4), now: Value::U32(2) },
    Change { at: 0x08, was: Value::F32(1.0), now: Value::F32(0.35) },
    Change { at: 0x20, was: Value::U32(1), now: Value::U32(2) },
    Change { at: 0x24, was: Value::U32(1), now: Value::U32(2) },
    Change { at: 0x28, was: Value::U32(1), now: Value::U32(2) },
    Change { at: 0x40, was: Value::U32(24), now: Value::U32(12) },
    Change { at: 0xbc, was: Value::Flags([1; 5]), now: Value::Flags([0; 5]) },
    Change { at: 0xdc, was: Value::F32(50.0), now: Value::F32(0.0) },
    Change { at: 0xe0, was: Value::F32(50.0), now: Value::F32(0.0) },
    Change { at: 0xe4, was: Value::F32(50.0), now: Value::F32(0.0) },
    Change { at: 0xf8, was: Value::U32(5), now: Value::U32(3) },
];

fn u32_at(entry: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]])
}

fn f32_at(entry: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(entry, at))
}

fn flags_at(entry: &[u8], at: usize) -> [u8; 5] {
    [entry[at], entry[at + 1], entry[at + 2], entry[at + 3], entry[at + 4]]
}

fn put_u32(entry: &mut [u8], at: usize, v: u32) {
    entry[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_f32(entry: &mut [u8], at: usize, v: f32) {
    put_u32(entry, at, v.to_bits());
}

fn put_flags(entry: &mut [u8], at: usize, v: [u8; 5]) {
    entry[at..at + 5].copy_from_slice(&v);
}

/// Whether every documented scalar of the stock preset holds in `entry`.
fn signature_matches(entry: &[u8]) -> bool {
    SIGNATURE.iter().all(|&(at, value)| value.matches(entry, at))
}

/// Applies `which` to a copy of the entry when every signature field and every changed
/// field holds its stock value. `None` when the bytes are not the stock preset.
fn mutate(entry: &mut [u8; PRESET_LEN], which: Which) -> Option<Vec<Change>> {
    if !signature_matches(entry) {
        return None;
    }
    let changes = which.changes();
    if !changes.iter().all(|change| change.was.matches(entry, change.at)) {
        return None;
    }
    for change in changes {
        change.now.write(entry, change.at);
    }
    Some(changes.to_vec())
}

/// Whether a `PRESET_LEN`-byte entry at image offset `at` lies inside an image of `size`.
fn inside(at: usize, size: usize) -> bool {
    at.checked_add(PRESET_LEN).is_some_and(|end| end <= size)
}

fn le_u32(image: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(image.get(at..at + 4)?.try_into().ok()?))
}

/// The `.data` section's RVA range, from the mapped image's own headers (the first
/// [`HEADERS`] bytes at its base). `None` when the headers cannot be read or there is no
/// `.data` section.
fn data_section(image: &[u8]) -> Option<std::ops::Range<usize>> {
    const PE32_PLUS: u16 = 0x20b;
    if image.len() < HEADERS || !image.starts_with(b"MZ") {
        return None;
    }
    let pe = le_u32(image, 0x3c)? as usize;
    if !image.get(pe..)?.starts_with(b"PE\0\0") {
        return None;
    }
    let magic = u16::from_le_bytes(image.get(pe + 24..pe + 26)?.try_into().ok()?);
    if magic != PE32_PLUS {
        return None;
    }
    let sections = usize::from(u16::from_le_bytes(image.get(pe + 6..pe + 8)?.try_into().ok()?));
    let optional = usize::from(u16::from_le_bytes(image.get(pe + 20..pe + 22)?.try_into().ok()?));
    let table = pe.checked_add(24)?.checked_add(optional)?;
    for index in 0..sections {
        let at = table.checked_add(index.checked_mul(40)?)?;
        let name = image.get(at..at + 8)?;
        if name.starts_with(b".data\0") {
            let size = le_u32(image, at + 8)? as usize;
            let rva = le_u32(image, at + 12)? as usize;
            return Some(rva..rva.checked_add(size)?);
        }
    }
    None
}

/// Every 4-byte aligned offset in `bytes` (the image's `.data`, whose RVA is
/// `section_at`) whose next [`PRESET_LEN`] bytes match the composite signature.
fn candidates(bytes: &[u8], section_at: usize) -> Vec<usize> {
    let mut hits = Vec::new();
    let mut at = 0;
    while at + PRESET_LEN <= bytes.len() {
        let entry = &bytes[at..at + PRESET_LEN];
        if signature_matches(entry) {
            hits.push(section_at + at);
        }
        at += 4;
    }
    hits
}

/// What became of [`apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    /// The entry matched the stock signature and the profile's fields were written.
    Done,
    /// The pinned entry is not the stock preset: left alone.
    Differs,
    /// Discovery only: this many entries matched the signature; nothing written.
    Scanned(usize),
    /// Not done, with the reason.
    Failed(&'static str),
}

/// Bytes of the mapped image's headers read for the section table.
const HEADERS: usize = 0x1000;

/// Applies `which` to the entry at [`PRESET_AT`] in the mapped image of `size` bytes at
/// `base`.
///
/// # Safety
/// `base` is the title image mapped by the loader, `size` its size of image, the image
/// stays mapped for the duration, no thread runs its code, and nothing else changes its
/// page protections until this returns.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, which: Which) -> Patched {
    // SAFETY: caller's contract.
    unsafe { apply_at(base, size, PRESET_AT, which) }
}

/// [`apply`] at `site_at`, so a test can patch a buffer of its own.
///
/// # Safety
/// As [`apply`].
#[cfg(windows)]
unsafe fn apply_at(base: usize, size: usize, site_at: usize, which: Which) -> Patched {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

    if !inside(site_at, size) {
        tracing::warn!(
            entry = %format_args!("{site_at:#x}"),
            size,
            "rt preset: the entry is outside the image"
        );
        return Patched::Failed("the entry lies outside the image");
    }
    let scanning = std::env::var("LVINUX_RT_PRESET_SCAN").as_deref() == Ok("1");
    if scanning || which == Which::Scan {
        let hits = scan_image(base, size);
        if which == Which::Scan {
            tracing::info!(
                table = %format_args!("{PRESET_TABLE:#x}"),
                presets = PRESETS,
                hits = hits.len(),
                "rt preset: scan of .data (LVINUX_RT_PRESET_SCAN=1); nothing changed"
            );
            return Patched::Scanned(hits.len());
        }
        // A profile with SCAN=1: mutate only when the signature is unambiguous and the
        // one hit is the entry the RVA pins.
        if hits != [site_at] {
            tracing::warn!(
                hits = hits.len(),
                entry = %format_args!("{site_at:#x}"),
                "rt preset: scan is not exactly one hit at the pinned entry; refusing to patch"
            );
            return Patched::Failed("the scan did not find exactly the pinned entry");
        }
    }

    let at = base + site_at;
    let mut before = [0u8; PRESET_LEN];
    // SAFETY: the entry lies inside the mapped image (checked above).
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, before.as_mut_ptr(), PRESET_LEN) };
    let mut entry = before;
    let Some(changes) = mutate(&mut entry, which) else {
        tracing::warn!(
            entry = %format_args!("{site_at:#x}"),
            len = PRESET_LEN,
            blake3 = %blake3::hash(&before).to_hex(),
            "rt preset: the pinned entry is not the stock preset (signature differs); left alone"
        );
        return Patched::Differs;
    };

    // The entry starts 0x860 into its page (`PRESET_AT & 0xfff`) and ends in the same
    // one (`0x860 + PRESET_LEN = 0x960`), so both endpoints are made writable and each
    // original protection is kept for the restore (as frame_rate does).
    let mut saved: [(usize, u32); 2] = [(0, 0); 2];
    let mut saved_len = 0;
    for page in [at, at + PRESET_LEN - 1] {
        let mut old = 0;
        // SAFETY: the entry is inside the image; the caller guarantees stable mappings
        // and that no thread executes or maps anything until this returns.
        if unsafe { VirtualProtect(page as *const _, 1, PAGE_READWRITE, &mut old) } == 0 {
            for &(page, was) in saved[..saved_len].iter().rev() {
                let mut ignored = 0;
                // SAFETY: undoes the protection change just made.
                unsafe { VirtualProtect(page as *const _, 1, was, &mut ignored) };
            }
            return Patched::Failed("Windows would not make the entry writable");
        }
        saved[saved_len] = (page, old);
        saved_len += 1;
    }

    for change in &changes {
        let len = change.now.len();
        // SAFETY: `entry` is the verified, mutated copy of the same 256 bytes; the field
        // is wholly inside it, and the entry's pages are writable for this write.
        unsafe {
            std::ptr::copy_nonoverlapping(entry[change.at..].as_ptr(), (at + change.at) as *mut u8, len);
        }
    }

    for &(page, was) in saved[..saved_len].iter().rev() {
        let mut ignored = 0;
        // SAFETY: restores the protection saved above, in reverse order (two endpoints
        // on one page restore the original twice).
        if unsafe { VirtualProtect(page as *const _, 1, was, &mut ignored) } == 0 {
            tracing::warn!(
                offset = %format_args!("{:#x}", page - base),
                "rt preset: the entry's page protection could not be restored"
            );
        }
    }

    let mut after = [0u8; PRESET_LEN];
    // SAFETY: the entry lies inside the mapped image and is readable.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, after.as_mut_ptr(), PRESET_LEN) };
    if !changes.iter().all(|change| change.now.matches(&after, change.at)) {
        tracing::warn!(
            entry = %format_args!("{site_at:#x}"),
            "rt preset: a written field did not read back as asked"
        );
        return Patched::Failed("a written field did not read back as asked");
    }

    for change in &changes {
        tracing::info!(
            preset = which.name(),
            offset = %format_args!("{:#x}", change.at),
            old = %change.was.show(),
            new = %change.now.show(),
            "rt preset: field"
        );
    }
    tracing::info!(
        table = %format_args!("{PRESET_TABLE:#x}"),
        entry = %format_args!("{site_at:#x}"),
        len = PRESET_LEN,
        before = %blake3::hash(&before).to_hex(),
        after = %blake3::hash(&after).to_hex(),
        "rt preset: entry patched (LVINUX_RT_PRESET)"
    );
    Patched::Done
}

/// Walks the mapped image's `.data` for the composite signature and logs each candidate
/// (RVA, length, BLAKE3); returns their image RVAs.
#[cfg(windows)]
fn scan_image(base: usize, size: usize) -> Vec<usize> {
    let header_len = size.min(HEADERS);
    // SAFETY: the first page(s) of the mapped image, whose headers are committed.
    let headers = unsafe { std::slice::from_raw_parts(base as *const u8, header_len) };
    let Some(section) = data_section(headers) else {
        tracing::warn!("rt preset: the image's headers name no .data section");
        return Vec::new();
    };
    if section.end > size {
        tracing::warn!(
            start = %format_args!("{:#x}", section.start),
            end = %format_args!("{:#x}", section.end),
            size,
            "rt preset: .data lies outside the image; not scanned"
        );
        return Vec::new();
    }
    // SAFETY: `.data` is inside the mapped image.
    let bytes = unsafe { std::slice::from_raw_parts((base + section.start) as *const u8, section.len()) };
    let hits = candidates(bytes, section.start);
    for &hit in &hits {
        // SAFETY: a candidate is a whole 256-byte entry inside `.data`.
        let entry = unsafe { std::slice::from_raw_parts((base + hit) as *const u8, PRESET_LEN) };
        tracing::info!(
            rva = %format_args!("{hit:#x}"),
            len = PRESET_LEN,
            blake3 = %blake3::hash(entry).to_hex(),
            "rt preset: scan candidate"
        );
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documented scalars placed in a blank 256-byte entry: arithmetic, not the
    /// title's bytes, and written independently of `SIGNATURE` so the comparator is
    /// checked against the roadmap's values rather than against itself. Every other
    /// byte stays zero.
    fn stock() -> [u8; PRESET_LEN] {
        let mut entry = [0u8; PRESET_LEN];
        put_u32(&mut entry, 0x00, 32);
        put_u32(&mut entry, 0x04, 4);
        put_f32(&mut entry, 0x08, 1.0);
        for at in [0x20, 0x24, 0x28] {
            put_u32(&mut entry, at, 1);
        }
        put_u32(&mut entry, 0x40, 24);
        for (at, value) in [(0x50usize, 0.3f32), (0x54, 0.4), (0x58, 0.3), (0x5c, 0.3)] {
            put_f32(&mut entry, at, value);
        }
        put_flags(&mut entry, 0xbc, [1; 5]);
        for at in [0xdc, 0xe0, 0xe4] {
            put_f32(&mut entry, at, 50.0);
        }
        put_u32(&mut entry, 0xf8, 5);
        entry
    }

    #[test]
    fn the_signature_accepts_the_documented_entry_and_refuses_one_wrong_field() {
        let good = stock();
        assert!(signature_matches(&good));
        for &(at, value) in SIGNATURE {
            let mut wrong = good;
            wrong[at] ^= 1;
            assert!(!signature_matches(&wrong), "one wrong field at {at:#x}");
            assert!(mutate(&mut wrong, Which::Balanced).is_none(), "refused at {at:#x}");
            assert!(!value.matches(&wrong, at), "field at {at:#x}");
        }
        let mut blank = [0u8; PRESET_LEN];
        assert!(!signature_matches(&blank));
        assert!(mutate(&mut blank, Which::Performance).is_none());
    }

    #[test]
    fn balanced_writes_only_its_documented_offsets_and_values() {
        let before = stock();
        let mut after = before;
        let changes = mutate(&mut after, Which::Balanced).expect("the stock entry");
        assert_eq!(changes.len(), BALANCED.len());
        for (i, (was, now)) in before.iter().zip(&after).enumerate() {
            if was != now {
                assert!(
                    BALANCED
                        .iter()
                        .any(|change| (change.at..change.at + change.now.len()).contains(&i)),
                    "byte {i:#x} changed outside the documented fields"
                );
            }
        }
        for change in BALANCED {
            assert!(change.now.matches(&after, change.at), "field {:#x}", change.at);
        }
        assert_eq!(u32_at(&after, 0x04), 2);
        assert_eq!(f32_at(&after, 0x08).to_bits(), 0.5f32.to_bits());
        assert_eq!(u32_at(&after, 0x40), 12);
        for (at, value) in [(0x50usize, 0.2f32), (0x54, 0.3), (0x58, 0.2), (0x5c, 0.2)] {
            assert_eq!(f32_at(&after, at).to_bits(), value.to_bits(), "glossy {at:#x}");
        }
        for at in [0xdc, 0xe0, 0xe4] {
            assert_eq!(f32_at(&after, at), 35.0, "trace distance {at:#x}");
        }
        // Fields the balanced profile does not name keep their stock values.
        assert_eq!(u32_at(&after, 0x20), 1);
        assert_eq!(flags_at(&after, 0xbc), [1; 5]);
        assert_eq!(u32_at(&after, 0xf8), 5);
    }

    #[test]
    fn performance_writes_only_its_documented_offsets_and_values() {
        let before = stock();
        let mut after = before;
        let changes = mutate(&mut after, Which::Performance).expect("the stock entry");
        assert_eq!(changes.len(), PERFORMANCE.len());
        for (i, (was, now)) in before.iter().zip(&after).enumerate() {
            if was != now {
                assert!(
                    PERFORMANCE
                        .iter()
                        .any(|change| (change.at..change.at + change.now.len()).contains(&i)),
                    "byte {i:#x} changed outside the documented fields"
                );
            }
        }
        assert_eq!(u32_at(&after, 0x04), 2);
        assert_eq!(f32_at(&after, 0x08).to_bits(), 0.35f32.to_bits());
        for at in [0x20, 0x24, 0x28] {
            assert_eq!(u32_at(&after, at), 2, "RT target {at:#x}");
        }
        assert_eq!(u32_at(&after, 0x40), 12);
        assert_eq!(flags_at(&after, 0xbc), [0; 5]);
        for at in [0xdc, 0xe0, 0xe4] {
            assert_eq!(f32_at(&after, at), 0.0, "trace distance {at:#x}");
        }
        assert_eq!(u32_at(&after, 0xf8), 3);
        // Not named by offset and value in the roadmap: the glossy/specular ramps are
        // left at their stock values.
        assert_eq!(f32_at(&after, 0x50).to_bits(), 0.3f32.to_bits());
        assert_eq!(f32_at(&after, 0x54).to_bits(), 0.4f32.to_bits());
    }

    #[test]
    fn an_entry_must_fit_entirely_inside_the_image() {
        let size = PRESET_AT + PRESET_LEN + 0x100;
        assert!(inside(PRESET_AT, size));
        assert!(inside(size - PRESET_LEN, size));
        assert!(!inside(size - PRESET_LEN + 1, size));
        assert!(!inside(usize::MAX - 1, usize::MAX));
    }

    #[test]
    fn only_the_documented_profiles_are_parsed() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("")), None);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("off")), None);
        assert_eq!(parse(Some("stock")), None);
        assert_eq!(parse(Some("nonsense")), None);
        assert_eq!(parse(Some("balanced")), Some(Which::Balanced));
        assert_eq!(parse(Some(" 1 ")), Some(Which::Balanced));
        assert_eq!(parse(Some("performance")), Some(Which::Performance));
        assert_eq!(parse(Some("perf")), Some(Which::Performance));
        assert_eq!(parse(Some("2")), Some(Which::Performance));
        assert_eq!(parse(Some("scan")), Some(Which::Scan));
        assert_eq!(parse(Some("3")), Some(Which::Scan));
        assert!(Which::Scan.changes().is_empty());
    }

    #[test]
    fn the_scan_finds_only_whole_matching_entries() {
        let good = stock();
        let mut data = vec![0u8; 1024];
        data[64..64 + PRESET_LEN].copy_from_slice(&good);
        data[512..512 + PRESET_LEN].copy_from_slice(&good);
        data[768..768 + PRESET_LEN].copy_from_slice(&good);
        data[768 + 0x40] ^= 1;
        assert_eq!(candidates(&data, 0), vec![64, 512]);
        // RVAs are the image's, not the section's.
        assert_eq!(candidates(&data[64..], 0x1000), vec![0x1000, 0x1000 + 448]);
        // An entry that would run off the section's end is not a candidate.
        assert!(candidates(&data[1024 - PRESET_LEN + 1..], 0).is_empty());
    }

    #[test]
    fn the_data_section_is_read_from_the_headers() {
        let mut image = vec![0u8; HEADERS];
        image[0..2].copy_from_slice(b"MZ");
        image[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        image[0x40..0x44].copy_from_slice(b"PE\0\0");
        image[0x46..0x48].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections
        image[0x54..0x56].copy_from_slice(&0xf0u16.to_le_bytes()); // SizeOfOptionalHeader
        image[0x58..0x5a].copy_from_slice(&0x20bu16.to_le_bytes()); // PE32+ magic
        let table = 0x58 + 0xf0;
        image[table..table + 8].copy_from_slice(b".data\0\0\0");
        image[table + 8..table + 12].copy_from_slice(&0x1234u32.to_le_bytes()); // VirtualSize
        image[table + 12..table + 16].copy_from_slice(&0x8000u32.to_le_bytes()); // VirtualAddress
        assert_eq!(data_section(&image), Some(0x8000..0x8000 + 0x1234));
        // Not PE32+: refused rather than guessed (0x20b's first byte is 0x0b).
        image[0x58] = 0x0a;
        assert_eq!(data_section(&image), None);
        // A short buffer is not a mapped image.
        assert_eq!(data_section(&image[..0x800]), None);
    }

    /// The same entry in a buffer of its own: patched in memory, then refused a second
    /// time because its bytes are no longer the stock preset.
    #[cfg(windows)]
    #[test]
    fn apply_patches_a_matching_buffer_once() {
        let good = stock();
        let mut buffer = vec![0u8; 512];
        buffer[64..64 + PRESET_LEN].copy_from_slice(&good);
        // SAFETY: `buffer` is a live, writable heap allocation of 512 bytes.
        let first = unsafe { apply_at(buffer.as_mut_ptr() as usize, buffer.len(), 64, Which::Balanced) };
        assert_eq!(first, Patched::Done);
        let mut expected = good;
        mutate(&mut expected, Which::Balanced).expect("the stock entry");
        assert_eq!(&buffer[64..64 + PRESET_LEN], &expected[..]);
        // SAFETY: as above; the entry no longer matches the stock signature.
        let second = unsafe { apply_at(buffer.as_mut_ptr() as usize, buffer.len(), 64, Which::Performance) };
        assert_eq!(second, Patched::Differs);
        // SAFETY: as above; the entry lies outside the 512-byte buffer.
        let short = unsafe { apply_at(buffer.as_mut_ptr() as usize, 64 + PRESET_LEN - 1, 64, Which::Balanced) };
        assert_eq!(short, Patched::Failed("the entry lies outside the image"));
    }
}
