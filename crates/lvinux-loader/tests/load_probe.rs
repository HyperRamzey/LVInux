//! End-to-end: prepare, load, bind and call into a stand-in title
//! (tests/fixtures/hle-probe), without any game data.
#![cfg(windows)]

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::Command;

use lvinux_loader::{
    ImportResolver, Provenance, Resolution, UnimplementedPolicy, WithTitleDlls, prepare,
    unimplemented_call_count,
};
use lvinux_pe::ImportSymbol;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows_sys::Win32::System::Threading::{CreateThread, INFINITE, WaitForSingleObject};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Builds the fixture into its own target dir (the outer cargo holds the
/// lock on the main one while tests run), in the outer one's scratch folder
/// for tests, so that it follows `CARGO_TARGET_DIR` like the rest of the
/// build.
///
/// A cross-run under Wine cannot start the host's `cargo` from the Windows
/// test process, so `LVINUX_PROBE_DLL` may name a fixture built beforehand
/// (the path is used as given; a missing file fails the test like a failed
/// build). CI leaves it unset and builds here.
fn build_probe() -> PathBuf {
    if let Some(dll) = std::env::var_os("LVINUX_PROBE_DLL") {
        return PathBuf::from(dll);
    }
    let manifest = workspace_root().join("tests/fixtures/hle-probe/Cargo.toml");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("hle-probe");
    let status = Command::new(env!("CARGO"))
        .args(["build", "--quiet", "--manifest-path"])
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .status()
        .expect("running cargo");
    assert!(status.success(), "building hle-probe failed");
    target.join("debug").join("hle_probe.dll")
}

extern "system" fn fake_xgameruntime_initialize() -> i32 {
    0x1234
}
/// Asks for the current thread, as our logging does: on a thread std is
/// still starting, that must not abort the process.
extern "system" fn fake_get_tick_count() -> u32 {
    let _ = std::thread::current().id();
    777
}
extern "system" fn fake_delayed() -> u32 {
    4242
}

struct TestResolver;

impl ImportResolver for TestResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let dll = dll.to_ascii_lowercase();
        let ImportSymbol::Name { name, .. } = symbol else {
            return Resolution::Missing;
        };
        let hle = match (dll.as_str(), name.as_str()) {
            ("xgameruntime.dll", "XGameRuntimeInitialize") => {
                Some(fake_xgameruntime_initialize as *const () as usize)
            }
            ("kernel32.dll", "GetTickCount") => Some(fake_get_tick_count as *const () as usize),
            ("lvinux-probe-delayed.dll", "LVInuxProbeDelayed") => {
                Some(fake_delayed as *const () as usize)
            }
            _ => None,
        };
        if let Some(address) = hle {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        host(&dll, name)
            .map(|address| Resolution::Found {
                address,
                provenance: Provenance::Host,
            })
            .unwrap_or(Resolution::Missing)
    }
}

fn host(dll: &str, name: &str) -> Option<usize> {
    let dll = CString::new(dll).ok()?;
    let name = CString::new(name).ok()?;
    // SAFETY: NUL-terminated strings; loading system DLLs into the test process.
    unsafe {
        let module = LoadLibraryA(dll.as_ptr().cast());
        if module.is_null() {
            return None;
        }
        GetProcAddress(module, name.as_ptr().cast()).map(|f| f as *const () as usize)
    }
}

/// MXCSR's flush-to-zero (results) and denormals-are-zero (inputs) bits: the
/// console's float mode, which the loader gives a thread a title image starts.
const FTZ_DAZ: u32 = 0x8000 | 0x0040;

/// This thread's MXCSR word.
#[cfg(target_arch = "x86_64")]
fn mxcsr() -> u32 {
    let mut csr = 0u32;
    // SAFETY: reads this thread's SSE control word.
    unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack)) };
    csr
}

#[cfg(not(target_arch = "x86_64"))]
fn mxcsr() -> u32 {
    0
}

#[test]
fn loads_binds_and_calls_probe() {
    let dll = build_probe();
    let original = std::fs::read(&dll).unwrap();
    let prepared = prepare(&original).unwrap();

    let imports: Vec<_> = prepared
        .info
        .imports
        .iter()
        .map(|m| m.dll.to_ascii_lowercase())
        .collect();
    assert!(
        imports.contains(&"xgameruntime.dll".to_owned()),
        "{imports:?}"
    );
    assert!(
        imports.contains(&"lvinux-probe-missing.dll".to_owned()),
        "{imports:?}"
    );
    assert!(
        prepared
            .info
            .delay_imports
            .iter()
            .any(|m| m.dll.eq_ignore_ascii_case("lvinux-probe-delayed.dll")),
        "fixture must delay-load lvinux-probe-delayed.dll"
    );

    let dir = tempfile::tempdir().unwrap();
    let image = lvinux_loader::load(&prepared, dir.path()).unwrap();

    // The "title" ships lvinux-probe-title.dll: any real DLL will do.
    let title_dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        r"C:\Windows\System32\version.dll",
        title_dir.path().join("lvinux-probe-title.dll"),
    )
    .unwrap();
    let dlls =
        lvinux_loader::load_title_dlls(image.info(), title_dir.path(), dir.path(), &|_| true)
            .unwrap();
    let names: Vec<_> = dlls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["lvinux-probe-title.dll"]);
    let resolver = WithTitleDlls {
        inner: &TestResolver,
        dlls: &dlls,
    };
    for (_, dll) in &dlls {
        dll.bind_imports(&resolver, UnimplementedPolicy::ReturnZero)
            .unwrap();
        // SAFETY: its imports are bound, and it depends on no other title DLL.
        unsafe { dll.attach() }.unwrap();
    }
    let report = image
        .bind_imports(&resolver, UnimplementedPolicy::ReturnZero)
        .unwrap();
    assert_eq!(report.title, 1);

    assert_eq!(report.hle, 3);
    assert!(report.host > 0);
    assert_eq!(report.missing.len(), 1);
    assert_eq!(report.missing[0].symbol, "LVInuxProbeNotImplemented");

    let call = |name: &str| -> usize { image.export(name).unwrap_or_else(|| panic!("{name}")) };
    // SAFETY: the exports have the signatures declared in the fixture and
    // every import they use has been bound.
    unsafe {
        let f: extern "system" fn() -> i32 = std::mem::transmute(call("probe_xgameruntime_init"));
        assert_eq!(f(), 0x1234, "console API must reach our implementation");

        let f: extern "system" fn() -> u32 = std::mem::transmute(call("probe_tick"));
        assert_eq!(f(), 777, "host API must be overridable");

        let f: extern "system" fn() -> u32 = std::mem::transmute(call("probe_pid"));
        assert_eq!(f(), std::process::id(), "host API must pass through");

        let f: extern "system" fn() -> u32 = std::mem::transmute(call("probe_title"));
        assert_ne!(f(), 0, "title DLL export must be bound");

        let f: extern "system" fn() -> u32 = std::mem::transmute(call("probe_delayed"));
        assert_eq!(f(), 4242, "delay-loaded API must be bound");

        let before = unimplemented_call_count();
        let f: extern "system" fn() -> u64 = std::mem::transmute(call("probe_missing"));
        assert_eq!(f(), 0);
        assert_eq!(unimplemented_call_count(), before + 1);

        // Once attached, every thread start reaches its TLS callback and
        // DllMain (other tests may start threads too, hence at least one).
        assert!(
            image
                .info()
                .tls
                .as_ref()
                .is_some_and(|t| !t.callback_rvas.is_empty())
        );
        image.attach().unwrap();
        let f: extern "system" fn() -> u64 = std::mem::transmute(call("probe_thread_starts"));
        let before = f();
        // A thread std starts, as our runtime's workers are: notified
        // before std sets it up, which must still find its state pristine.
        // It also reports its MXCSR: a host thread keeps the host's float
        // mode, and the negative control below pins that.
        let worker = std::thread::Builder::new()
            .name("probe-worker".into())
            .spawn(|| (std::thread::current().name().map(str::to_owned), mxcsr()))
            .unwrap();
        let (worker_name, host_csr) = worker.join().unwrap();
        assert_eq!(worker_name.as_deref(), Some("probe-worker"));
        assert_eq!(
            host_csr & FTZ_DAZ,
            0,
            "host worker mxcsr {host_csr:#x}: a Rust-started thread must keep \
             FTZ and DAZ clear"
        );
        let mid = f();
        assert!(mid >> 32 > before >> 32 && mid as u32 > before as u32);
        let before = mid;
        // Starting in title code, as a title's threads do: the start routine
        // lies in the title image, which is how the loader tells a title
        // thread from a host one. The thread's own MXCSR cannot be sampled
        // from the start routine (Wine restores the thread's initial context
        // after the loader's TLS callbacks have run), so the word is recorded
        // by the title image's TLS callback, which the hook calls right after
        // setting the float mode.
        let start: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
            std::mem::transmute(call("probe_read_mxcsr"));
        let mut thread_id = 0u32;
        let thread = CreateThread(
            std::ptr::null(),
            0,
            Some(start),
            std::ptr::null(),
            0,
            &mut thread_id,
        );
        assert!(!thread.is_null());
        WaitForSingleObject(thread, INFINITE);
        // The start address is the classification input: it lies inside the
        // title image, so the hook must classify the thread as title-started.
        // Queried after the join (the handle keeps the thread object alive):
        // the address is recorded by the new thread's own start-up.
        let mut start_address = 0usize;
        // SAFETY: writes one pointer-sized start address into `start_address`.
        let status = NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start_address).cast(),
            std::mem::size_of::<usize>() as u32,
            std::ptr::null_mut(),
        );
        assert_eq!(status, 0, "querying the thread's start address");
        let base = image.base();
        assert!(
            start_address >= base && start_address - base < image.info().size_of_image as usize,
            "start {start_address:#x} is not inside the title image at {base:#x} (+{:#x})",
            image.info().size_of_image
        );
        CloseHandle(thread);
        assert_ne!(thread_id, 0, "CreateThread reported no thread id");
        let read: extern "system" fn(u32) -> u32 =
            std::mem::transmute(call("probe_thread_mxcsr"));
        let title_csr = read(thread_id);
        // The hook classified the thread by that start address and gave it
        // the console's float mode before the TLS callback recorded the
        // word. Forcing `started_by_title` false leaves the host word here.
        assert_eq!(
            title_csr & FTZ_DAZ,
            FTZ_DAZ,
            "title thread mxcsr {title_csr:#x} (host worker {host_csr:#x}): \
             FTZ and DAZ must be set"
        );
        assert_eq!(
            title_csr,
            host_csr | FTZ_DAZ,
            "title thread mxcsr {title_csr:#x}, host worker {host_csr:#x}: \
             only the two denormal bits may differ"
        );
        let after = f();
        assert!(
            after >> 32 > before >> 32,
            "TLS callback: {before:#x} → {after:#x}"
        );
        assert!(
            after as u32 > before as u32,
            "DllMain: {before:#x} → {after:#x}"
        );
        // It has static TLS, so Windows would refuse too.
        assert_eq!(
            lvinux_loader::disable_thread_calls(image.base()),
            Some(false)
        );
        assert_eq!(lvinux_loader::disable_thread_calls(1), None);

        // `FreeLibrary`'s notice, as a failed late load sends it.
        let f: extern "system" fn() -> u32 = std::mem::transmute(call("probe_detaches"));
        assert_eq!(f(), 0);
        image.detach();
        assert_eq!(f(), 1);
        image.unload();
    }
}

/// The Windows loader registers a DLL before it calls its `DllMain`: a
/// thread `DllMain` starts and waits for must hear `DLL_THREAD_ATTACH` for
/// that image, then `DLL_THREAD_DETACH`, before it is joined.
#[test]
fn a_thread_started_in_dll_main_hears_the_attach_notice() {
    let dll = build_probe();
    let original = std::fs::read(&dll).unwrap();
    let prepared = prepare(&original).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let image = lvinux_loader::load(&prepared, dir.path()).unwrap();

    let title_dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        r"C:\Windows\System32\version.dll",
        title_dir.path().join("lvinux-probe-title.dll"),
    )
    .unwrap();
    let dlls =
        lvinux_loader::load_title_dlls(image.info(), title_dir.path(), dir.path(), &|_| true)
            .unwrap();
    let resolver = WithTitleDlls {
        inner: &TestResolver,
        dlls: &dlls,
    };
    for (_, dll) in &dlls {
        dll.bind_imports(&resolver, UnimplementedPolicy::ReturnZero)
            .unwrap();
        // SAFETY: its imports are bound, and it depends on no other title DLL.
        unsafe { dll.attach() }.unwrap();
    }
    image
        .bind_imports(&resolver, UnimplementedPolicy::ReturnZero)
        .unwrap();
    // SAFETY: the imports are bound; the fixture's `DllMain` starts and
    // joins a thread before returning.
    unsafe { image.attach() }.unwrap();

    let call = |name: &str| -> usize { image.export(name).unwrap_or_else(|| panic!("{name}")) };
    // SAFETY: the exports have the signatures declared in the fixture.
    unsafe {
        let done: extern "system" fn() -> u32 =
            std::mem::transmute(call("probe_dllmain_thread_done"));
        assert_eq!(
            done(),
            1,
            "DllMain must have started and waited for its thread"
        );
        let notices: extern "system" fn() -> u64 =
            std::mem::transmute(call("probe_dllmain_thread"));
        let notices = notices();
        assert_eq!(
            notices >> 32,
            1,
            "DLL_THREAD_ATTACH before DllMain returned: {notices:#x}"
        );
        assert_eq!(
            notices as u32,
            1,
            "DLL_THREAD_DETACH for the same thread: {notices:#x}"
        );
        image.detach();
        image.unload();
    }
}

/// The loader sends a DLL's TLS callbacks before its `DllMain` on every
/// reason, process detach included: Wine's `MODULE_InitDLL`
/// (`dlls/ntdll/loader.c`) calls `call_tls_callbacks` before
/// `call_dll_entry_point` for all four reasons, and ReactOS's
/// `LdrpShutdownProcess` (`dll/ntdll/ldr/ldrinit.c`) runs
/// `LdrpCallTlsInitializers` before `LdrpCallInitRoutine` with
/// `DLL_PROCESS_DETACH`. Microsoft documents no order of its own, so the
/// fixture records the one it is given: swapping the two steps in
/// `LoadedImage::notify` turns this red.
#[test]
fn tls_callbacks_hear_the_process_notices_before_dll_main() {
    let dll = build_probe();
    let original = std::fs::read(&dll).unwrap();
    let prepared = prepare(&original).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let image = lvinux_loader::load(&prepared, dir.path()).unwrap();
    image
        .bind_imports(&TestResolver, UnimplementedPolicy::ReturnZero)
        .unwrap();
    // SAFETY: the imports are bound, and the fixture's `DllMain` starts and
    // joins a thread of its own before returning.
    unsafe { image.attach() }.unwrap();
    let order: extern "system" fn() -> u32 = unsafe {
        std::mem::transmute(image.export("probe_notice_order").expect("probe_notice_order"))
    };
    // SAFETY: as above; detach only sends the notice, the image stays mapped.
    let seen = unsafe {
        image.detach();
        order()
    };
    let [dllmain_attach, tls_attach, dllmain_detach, tls_detach] = seen.to_be_bytes();
    assert_eq!(
        (dllmain_attach, tls_attach),
        (2, 1),
        "attach: the TLS callback hears it first, DllMain second: {seen:#010x}"
    );
    assert_eq!(
        (dllmain_detach, tls_detach),
        (2, 1),
        "detach: the TLS callback hears it first, DllMain second: {seen:#010x}"
    );
    // SAFETY: no thread of ours uses the image any more.
    unsafe { image.unload() };
}

#[test]
fn maps_a_title_dll_the_title_loads_itself() {
    let title_dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    // Any real DLL will do; it imports only host DLLs, which are not in the folder.
    std::fs::copy(
        r"C:\Windows\System32\version.dll",
        title_dir.path().join("Late.dll"),
    )
    .unwrap();
    let load = |name: &str, wanted: &dyn Fn(&str) -> bool| {
        lvinux_loader::load_title_dll(name, title_dir.path(), cache.path(), wanted).unwrap()
    };
    let dlls = load("LATE.DLL", &|_| true);
    let names: Vec<_> = dlls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["late.dll"]);
    assert!(dlls[0].1.export("GetFileVersionInfoW").is_some());
    assert!(load("absent.dll", &|_| true).is_empty());
    assert!(load("late.dll", &|_| false).is_empty());
}
