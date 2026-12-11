//! Static samplers given to the card's driver in one order in every process.
//!
//! The driver (NVIDIA, 4070 SUPER) keeps static samplers in a table of its
//! own, in the order in which a process first makes each, and a compiled
//! pipeline holds its samplers' places in that table (`library`'s
//! `with_static_samplers`). The driver's cache on disk finds a pipeline again
//! only where those places are the same. The title's pipelines are made by
//! several threads in the order the title asks for them, so the places
//! differed from run to run and from the processes of `lvinux warm`:
//!
//! - 120 pipelines made by `lvinux warm --these` from a folder never used
//!   before: 13.6 s the first time, 0.6 s again in the same order, 2.5 s in
//!   the reverse order (compiled again), 0.6 s in the reverse order again.
//! - The title started to its menu from a folder whose pipelines `lvinux
//!   warm` had all made: 15 pipelines a second with 12 processors busy for
//!   13 s, on the first start and on every later one; the opening then ran
//!   at 3 to 9 frames a second for 30 s with up to 900 draws dropped
//!   (launcher run rel3, 2026-11-27). The driver's cache grew by 46 MB with
//!   every such start. A folder used for two days of runs held 6.0 GB of
//!   such variants and found most of them.
//!
//! So every distinct static sampler is written to a list in the cache
//! ([`FILE`], one line each, in the order first met), and every process
//! makes them all in that order when its device is made ([`prime`]), in root
//! signatures of their own that live as long as the process: a sampler's
//! place is then its line in the list, whoever asks first. A sampler met
//! later ([`know`]) is added at the end, by one process at a time. The title
//! has 28 in all (the driver's table holds 2,032).
//!
//! `LVINUX_SAMPLER_ORDER=0`: in the order each process makes them, as before.
//!
//! The samplers made by [`prime`] hold the same places in every process: the
//! first ones the driver is given, in the list's order. A pipeline whose
//! samplers are all among them has the same places wherever it is made or
//! loaded, so the pipeline library may keep it ([`primed_places`]). Those met
//! later in a run may come after other static samplers of the layer's own
//! (the composite's, the tiles') and are made in every run until a start
//! primes them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use lvinux_shader::emit::StaticSampler;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// The list, beside the pipeline library.
const FILE: &str = "static-samplers.txt";
/// The list written whole, then renamed over [`FILE`].
const TEMP: &str = "static-samplers.txt.new";
/// The lock that makes one process at a time read the list, make what it
/// names and write it back. It is a file of its own: the list is never held
/// open for writing, so a reader (`order`, another process's warm) sees the
/// last complete list and is not blocked by a writer.
const LOCK: &str = "static-samplers.lock";

/// A sampler as the host is given it: filter, the three address modes, the
/// LOD bias (bits), the anisotropy, the comparison, the border, the least
/// and the greatest LOD (bits).
type Words = [u32; 10];

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Those made so far in this process, for [`know`]'s quick answer.
static SEEN: RwLock<Option<HashSet<Words>>> = RwLock::new(None);

struct Made {
    known: HashSet<Words>,
    /// The words the driver took (`root_with` succeeded): what the list's
    /// file keeps across [`sync`] calls.
    taken: HashSet<Words>,
    /// The root signatures that hold them: kept, so that the driver keeps
    /// their places.
    kept: Vec<ID3D12RootSignature>,
}

// SAFETY: D3D12 objects are free-threaded; these are only held.
unsafe impl Send for Made {}

static MADE: Mutex<Option<Made>> = Mutex::new(None);

/// The samplers [`prime`] made and their places in the driver's table (the
/// order they were made in), set once.
static PRIMED: OnceLock<std::collections::HashMap<Words, u32>> = OnceLock::new();

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_SAMPLER_ORDER").is_none_or(|v| v != "0"))
}

/// The list is kept in `dir` (the pipelines' folder of the cache) from now on.
pub(crate) fn use_folder(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// What `lvinux warm` adds to its fingerprint: pipelines made with the
/// samplers in another order are not the driver's to find again.
pub(crate) fn order() -> Vec<u8> {
    if !on() {
        return Vec::new();
    }
    // (The text names the scheme: changed when the samplers came to be made
    // first of all, before Streamline has the device.)
    let mut bytes = b"static samplers in one order, made first\n".to_vec();
    if let Some(listed) = DIR.get().and_then(|d| read_list(d)) {
        bytes.extend_from_slice(listed.as_bytes());
    }
    bytes
}

/// Makes the samplers of the list, in its order: called when the device is
/// made, before anything else has a static sampler.
pub(crate) fn prime(device: &ID3D12Device) {
    if on() {
        let (made, new) = sync(device, &[]);
        let places = new.into_iter().zip(0u32..).collect();
        let _ = PRIMED.set(places);
        tracing::info!(samplers = made, "static samplers made in the order of the cache's list");
    }
}

/// The places of `samplers` in the driver's table where [`prime`] made them
/// all, else `None` (the order off, not primed, or one met only in this run).
pub(crate) fn primed_places(samplers: &[StaticSampler]) -> Option<Vec<u32>> {
    if !on() {
        return None;
    }
    let primed = PRIMED.get()?;
    let host = crate::host::host_made()?;
    let supported = crate::sampler::aniso_point_mip(&host.device);
    samplers.iter().map(|s| primed.get(&words(s, supported)).copied()).collect()
}

/// A shader with these static samplers is about to get a pipeline, or was
/// translated: those not yet in the list are added to it and made.
pub(crate) fn know(samplers: &[StaticSampler]) {
    if samplers.is_empty() || !on() {
        return;
    }
    // Not `host()`: a translation must not open the device.
    let Some(host) = crate::host::host_made() else { return };
    let supported = crate::sampler::aniso_point_mip(&host.device);
    let words: Vec<Words> = samplers.iter().map(|s| words(s, supported)).collect();
    {
        let seen = SEEN.read().unwrap_or_else(|e| e.into_inner());
        if seen.as_ref().is_some_and(|seen| words.iter().all(|w| seen.contains(w))) {
            return;
        }
    }
    sync(&host.device, &words);
}

/// A root signature of the host's own (`blob`, compiled from a
/// `[RootSignature]`) is about to be made: its static samplers take their
/// places in the list like the title's. Left out, such a sampler is made
/// where a process first asks for it (the composer's at the first present
/// with two planes), and the title's samplers met after it take other places
/// than in a process that asked for it later.
pub(crate) fn know_own(device: &ID3D12Device, blob: &[u8]) {
    if !on() {
        return;
    }
    // SAFETY: the blob lives through the calls; the deserializer owns the
    // description it hands back until it is dropped, after its last use.
    let words: Vec<Words> = unsafe {
        let mut d: Option<ID3D12VersionedRootSignatureDeserializer> = None;
        let made = D3D12CreateVersionedRootSignatureDeserializer(
            blob.as_ptr().cast(),
            blob.len(),
            &<ID3D12VersionedRootSignatureDeserializer as windows::core::Interface>::IID,
            std::ptr::from_mut(&mut d).cast(),
        );
        let Some(d) = d.filter(|_| made.is_ok()) else {
            tracing::warn!(error = ?made, "a root signature of the host's own was not read: its static samplers are not in the list");
            return;
        };
        let Ok(desc) = d.GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_1) else { return };
        let desc = &(*desc).Anonymous.Desc_1_1;
        if desc.NumStaticSamplers == 0 {
            return;
        }
        std::slice::from_raw_parts(desc.pStaticSamplers, desc.NumStaticSamplers as usize)
            .iter()
            .map(|s| {
                [
                    s.Filter.0 as u32,
                    s.AddressU.0 as u32,
                    s.AddressV.0 as u32,
                    s.AddressW.0 as u32,
                    s.MipLODBias.to_bits(),
                    s.MaxAnisotropy,
                    s.ComparisonFunc.0 as u32,
                    s.BorderColor.0 as u32,
                    s.MinLOD.to_bits(),
                    s.MaxLOD.to_bits(),
                ]
            })
            .collect()
    };
    sync(device, &words);
}

/// A sampler as the host is given it. The LOD bias is clamped by
/// [`host_words`], so the list's line and the priming key hold the value the
/// root signature is given, not the console's raw one.
fn words(s: &StaticSampler, aniso_point_mip_supported: bool) -> Words {
    let [u, v, w] = s.address;
    host_words([
        s.filter_for_host(aniso_point_mip_supported),
        u,
        v,
        w,
        s.mip_lod_bias.to_bits(),
        s.max_anisotropy,
        s.comparison,
        s.border,
        s.min_lod.to_bits(),
        s.max_lod.to_bits(),
    ])
}

/// The words as the host is given them: the LOD bias clamped to D3D12's
/// static-sampler range by the same rule the pipeline's own root signature
/// uses (`StaticSampler::mip_lod_bias_for_host`, `pipeline/host.rs:709`).
/// The console's signed 14-bit 6.8 field spans `[-32.0, +31.996]`, and
/// `D3D12SerializeVersionedRootSignature` refuses a static sampler outside
/// `[-16.0, 15.99]`; keyed raw, such a sampler was written to the list but
/// never made, warned about on every start, and kept its pipelines out of the
/// library. Reading a line through this also heals a list an older build
/// poisoned with the raw value.
fn host_words(w: Words) -> Words {
    let mut host = w;
    let bias = StaticSampler {
        filter: 0,
        address: [0; 3],
        mip_lod_bias: f32::from_bits(w[4]),
        max_anisotropy: 0,
        comparison: 0,
        border: 0,
        min_lod: 0.0,
        max_lod: 0.0,
    };
    host[4] = bias.mip_lod_bias_for_host().to_bits();
    host
}

/// What the list's file holds after [`sync`]: the words the driver has taken
/// (`taken`, in this process) that `listed` holds, in the list's order and
/// with their raw forms healed to the clamped ones, then the words taken for
/// the first time this call (`fresh`). A word the driver refused is dropped,
/// so its warning is not repeated on every start; a word taken before stays,
/// whatever call took it.
fn kept_lines(listed: &str, taken: &HashSet<Words>, fresh: &[Words]) -> String {
    let mut wanted = String::new();
    let mut written = HashSet::new();
    for w in listed.lines().filter_map(parse).map(host_words) {
        if taken.contains(&w) && written.insert(w) {
            wanted.push_str(&line(&w));
            wanted.push('\n');
        }
    }
    for w in fresh {
        if written.insert(*w) {
            wanted.push_str(&line(w));
            wanted.push('\n');
        }
    }
    wanted
}

fn line(w: &Words) -> String {
    w.iter().map(|v| format!("{v:x}")).collect::<Vec<_>>().join(" ")
}

fn parse(line: &str) -> Option<Words> {
    let mut words = [0u32; 10];
    let mut given = line.split_ascii_whitespace();
    for w in &mut words {
        *w = u32::from_str_radix(given.next()?, 16).ok()?;
    }
    given.next().is_none().then_some(words)
}

/// The list's lock, open for this process alone (others wait in their own
/// call of this), or `None` after ten seconds. The list itself is never held
/// open for writing: a reader must see the last complete list.
fn open_alone(dir: &Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let _ = std::fs::create_dir_all(dir);
    let began = Instant::now();
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(dir.join(LOCK)) {
            Ok(file) => return Some(file),
            Err(e) if began.elapsed() < Duration::from_secs(10) => {
                // (32: another process has it open.)
                let _ = e;
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                tracing::warn!(error = %e, "the list of static samplers could not be locked; their order is this process's own");
                return None;
            }
        }
    }
}

/// The list's file as it is: the last complete one (a writer publishes it by
/// rename), empty when there is none yet, and `None` when it cannot be read.
fn read_list(dir: &Path) -> Option<String> {
    match std::fs::read_to_string(dir.join(FILE)) {
        Ok(listed) => Some(listed),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    }
}

/// Publishes `wanted` as the list: written whole to a file of its own, then
/// renamed over the list. A reader sees the last complete list, never one
/// half written, and a crash between the write and the rename leaves the old
/// list whole. The caller holds [`open_alone`]'s lock, so one process at a
/// time publishes.
fn write_list(dir: &Path, wanted: &str) -> std::io::Result<()> {
    let temp = dir.join(TEMP);
    std::fs::write(&temp, wanted.as_bytes())?;
    std::fs::rename(&temp, dir.join(FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// Makes what the list holds and this process has not made yet, in the
/// list's order, then `mine` where new (added to the list). How many this
/// process has made in all, and those of this call the driver took, in order.
fn sync(device: &ID3D12Device, mine: &[Words]) -> (usize, Vec<Words>) {
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(|| Made { known: HashSet::new(), taken: HashSet::new(), kept: Vec::new() });
    // The lock is held from before the list is read to after it is published:
    // one process at a time adds to it, and its order is every process's.
    let dir = DIR.get();
    let mut lock = None;
    let mut listed = String::new();
    let mut read = false;
    if let Some(dir) = dir
        && let Some(file) = open_alone(dir)
    {
        lock = Some(file);
        if let Some(text) = read_list(dir) {
            listed = text;
            read = true;
        }
    }
    let mut new = Vec::new();
    for w in listed.lines().filter_map(parse).map(host_words) {
        if made.known.insert(w) {
            new.push(w);
        }
    }
    for w in mine.iter().map(|w| host_words(*w)) {
        if made.known.insert(w) {
            new.push(w);
        }
    }
    let mut fresh = Vec::with_capacity(new.len());
    for w in &new {
        match root_with(device, w) {
            Ok(root) => {
                made.kept.push(root);
                made.taken.insert(*w);
                fresh.push(*w);
            }
            Err(e) => tracing::warn!(error = %e, sampler = line(w), "a static sampler of the list was refused"),
        }
    }
    // The file keeps every word the driver has taken, in the list's order: a
    // refused word is dropped rather than warned about on every start, and a
    // raw LOD bias an older build wrote is healed to the clamped word read
    // above. (A word taken by an earlier call is not in `fresh` and stays
    // through `made.taken`.)
    if read
        && let Some(dir) = dir
    {
        let wanted = kept_lines(&listed, &made.taken, &fresh);
        if wanted != listed
            && let Err(e) = write_list(dir, &wanted)
        {
            tracing::warn!(error = %e, "the list of static samplers was not written");
        }
    }
    drop(lock);
    let mut seen = SEEN.write().unwrap_or_else(|e| e.into_inner());
    seen.get_or_insert_default().extend(new);
    (made.known.len(), fresh)
}

/// A root signature with the one static sampler `w`.
fn root_with(device: &ID3D12Device, w: &Words) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(w[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(w[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(w[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(w[3] as i32),
        MipLODBias: f32::from_bits(w[4]),
        MaxAnisotropy: w[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(w[7] as i32),
        MinLOD: f32::from_bits(w[8]),
        MaxLOD: f32::from_bits(w[9]),
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                ..Default::default()
            },
        },
    };
    // SAFETY: the description points at `sampler`, which lives through the
    // call; the blob is read in full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_reads_back_as_its_sampler() {
        let w: Words = [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0x4140_0000];
        assert_eq!(parse(&line(&w)), Some(w));
        assert_eq!(parse("15 3 3"), None);
        assert_eq!(parse("15 3 3 3 0 1 1 0 0 41400000 7"), None);
        assert_eq!(parse(""), None);
    }

    /// The list's line and the priming key hold the LOD bias the pipeline's
    /// own root signature is given (`mip_lod_bias_for_host`), never the
    /// console's raw 6.8 value: `0x1800` (+24.0) and `0x1FFF` (+31.996) are
    /// outside D3D12's `[-16.0, 15.99]` and are refused when serialized raw.
    #[test]
    fn the_list_keeps_the_lod_bias_the_root_signature_uses() {
        for raw in [0x2000u32, 0x2800, 0x3000, 0x0080, 0x0FFD, 0x0FFE, 0x1800, 0x1FFF] {
            // Word 2 of the console's sampler holds the signed 6.8 bias.
            let s = StaticSampler::from_words([0, 0, raw, 0]);
            let w = words(&s, false);
            assert_eq!(w[4], s.mip_lod_bias_for_host().to_bits(), "raw bias {raw:#x}");
            assert_eq!(
                host_words(parse(&line(&w)).unwrap()),
                w,
                "the line reads back as the word the driver is given"
            );
        }
        let nan = StaticSampler {
            mip_lod_bias: f32::NAN,
            ..StaticSampler::from_words([0; 4])
        };
        assert_eq!(words(&nan, false)[4], 0, "a NaN bias is the host's zero");
    }

    /// A line an older build wrote with the raw bias is read as the clamped
    /// word, so it is made instead of being refused on every start; the file
    /// then keeps the healed line, and drops a word the driver refused.
    #[test]
    fn a_poisoned_line_is_healed_on_read() {
        use std::collections::HashSet;
        let raw: Words = [0x15, 3, 3, 3, 24.0f32.to_bits(), 1, 1, 0, 0, 0x4140_0000];
        assert_ne!(raw[4], 15.99f32.to_bits(), "the raw word the old build wrote");
        let healed = host_words(raw);
        assert_eq!(healed[4], 15.99f32.to_bits());
        assert_eq!(host_words(parse(&line(&raw)).unwrap()), healed);
        let taken: HashSet<Words> = [healed].into_iter().collect();
        let listed = format!("{}\n", line(&raw));
        assert_eq!(kept_lines(&listed, &taken, &[]), format!("{}\n", line(&healed)));
        assert_ne!(kept_lines(&listed, &taken, &[]), listed, "the raw line is not kept");
        assert_eq!(kept_lines(&listed, &HashSet::new(), &[]), "", "a refused word is dropped");
        // A word an earlier sync took stays when a later one rewrites the
        // file, in its order; the words taken now are appended after it.
        let earlier: Words = [0x15, 3, 3, 3, 0.5f32.to_bits(), 1, 1, 0, 0, 0x4140_0000];
        let listed = format!("{}\n{}\n", line(&healed), line(&earlier));
        let taken: HashSet<Words> = [healed, earlier].into_iter().collect();
        let latest: Words = [0x15, 3, 3, 3, (-1.0f32).to_bits(), 2, 1, 0, 0, 0x4140_0000];
        assert_eq!(
            kept_lines(&listed, &taken, &[latest]),
            format!("{}\n{}\n{}\n", line(&healed), line(&earlier), line(&latest)),
            "earlier words stay in their order"
        );
    }

    fn scratch() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("lvinux-samplers-{}-{n}", std::process::id()))
    }

    /// A reader of the list (another process's `order`, `lvinux warm` while a
    /// run makes pipelines) is never blocked by a writer and never sees a
    /// half-written list: with the lock held, it reads the last complete one.
    /// While the lock was the list itself, opening it for writing made this
    /// read fail (a sharing violation) and the fingerprint lost the order.
    #[test]
    fn a_reader_sees_the_last_complete_list_while_the_writer_holds_the_lock() {
        let dir = scratch();
        std::fs::create_dir_all(&dir).unwrap();
        let w: Words = [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0x4140_0000];
        let listed = format!("{}\n", line(&w));
        write_list(&dir, &listed).unwrap();
        // A writer inside `sync`: the lock is held, the list being made again.
        let lock = open_alone(&dir).expect("the lock");
        assert_eq!(read_list(&dir).as_deref(), Some(listed.as_str()), "the reader sees the last complete list");
        assert_eq!(
            read_list(&dir).and_then(|l| l.lines().filter_map(parse).next()),
            Some(w),
            "and reads it as its sampler"
        );
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A write that cannot be published leaves the last complete list as it
    /// was: the new list is made in a file of its own and only a successful
    /// one is renamed over the list. The in-place rewrite truncated the list
    /// before writing it, so a crash or a full disk there lost every line.
    #[test]
    fn a_failed_publish_leaves_the_last_complete_list() {
        let dir = scratch();
        std::fs::create_dir_all(&dir).unwrap();
        let w: Words = [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0x4140_0000];
        let listed = format!("{}\n", line(&w));
        write_list(&dir, &listed).unwrap();
        // The temporary name is taken by a directory: making the new list fails.
        std::fs::create_dir(dir.join(TEMP)).unwrap();
        assert!(write_list(&dir, "").is_err(), "the publish fails");
        assert_eq!(read_list(&dir).as_deref(), Some(listed.as_str()), "the old list is whole");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
