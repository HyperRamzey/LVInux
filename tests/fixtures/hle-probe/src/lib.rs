//! A stand-in for a title, written by us. It imports from DLLs that do not
//! exist on a PC, which is exactly the situation lvinux-loader handles.
//! Loaded normally, this DLL would fail with "module not found".

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

const DLL_PROCESS_ATTACH: u32 = 1;
const DLL_PROCESS_DETACH: u32 = 0;
const DLL_THREAD_ATTACH: u32 = 2;
const DLL_THREAD_DETACH: u32 = 3;
const CREATE_SUSPENDED: u32 = 0x4;
const INFINITE: u32 = 0xffff_ffff;

#[link(name = "xgameruntime", kind = "raw-dylib")]
unsafe extern "system" {
    fn XGameRuntimeInitialize() -> i32;
}

#[link(name = "lvinux-probe-missing", kind = "raw-dylib")]
unsafe extern "system" {
    fn LVInuxProbeNotImplemented(x: u64) -> u64;
}

// A DLL the "title" ships; the test supplies a renamed copy of version.dll.
#[link(name = "lvinux-probe-title", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetFileVersionInfoSizeW(path: *const u16, handle: *mut u32) -> u32;
}

// Delay-loaded (see build.rs): bound through the delay-load table.
#[link(name = "lvinux-probe-delayed", kind = "raw-dylib")]
unsafe extern "system" {
    fn LVInuxProbeDelayed() -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetTickCount() -> u32;
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn CreateThread(
        attributes: *const c_void,
        stack: usize,
        start: Option<unsafe extern "system" fn(*mut c_void) -> u32>,
        parameter: *mut c_void,
        flags: u32,
        id: *mut u32,
    ) -> *mut c_void;
    fn ResumeThread(thread: *mut c_void) -> u32;
    fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

/// Console-only API, answered by the resolver's HLE implementation.
#[unsafe(no_mangle)]
pub extern "system" fn probe_xgameruntime_init() -> i32 {
    unsafe { XGameRuntimeInitialize() }
}

/// Exists on the host too, but the resolver overrides it.
#[unsafe(no_mangle)]
pub extern "system" fn probe_tick() -> u32 {
    unsafe { GetTickCount() }
}

/// Exists on the host and is passed through to it.
#[unsafe(no_mangle)]
pub extern "system" fn probe_pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

/// An export of a title-shipped DLL: the version-info size of kernel32.dll.
#[unsafe(no_mangle)]
pub extern "system" fn probe_title() -> u32 {
    let path: Vec<u16> = r"C:\Windows\System32\kernel32.dll"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut handle = 0;
    unsafe { GetFileVersionInfoSizeW(path.as_ptr(), &mut handle) }
}

/// A delay-loaded console API.
#[unsafe(no_mangle)]
pub extern "system" fn probe_delayed() -> u32 {
    unsafe { LVInuxProbeDelayed() }
}

/// Nobody implements this one: it must land in an unimplemented-import stub.
#[unsafe(no_mangle)]
pub extern "system" fn probe_missing() -> u64 {
    unsafe { LVInuxProbeNotImplemented(42) }
}

/// The MXCSR word each thread had when this image heard its attach notice,
/// by thread id: the loader's hook gives a title thread FTZ+DAZ and sends
/// the notice immediately afterwards, so the TLS callback sees the hook's
/// outcome even where the platform restores the thread's initial CPU state
/// before its start routine runs (Wine does that).
const MXCSR_SLOTS: usize = 16;
static MXCSR_NEXT: AtomicU32 = AtomicU32::new(0);
static MXCSR_IDS: [AtomicU32; MXCSR_SLOTS] = [const { AtomicU32::new(0) }; MXCSR_SLOTS];
static MXCSR_WORDS: [AtomicU32; MXCSR_SLOTS] = [const { AtomicU32::new(0) }; MXCSR_SLOTS];

/// This thread's MXCSR word.
#[cfg(target_arch = "x86_64")]
fn mxcsr() -> u32 {
    let mut csr = 0u32;
    // SAFETY: reads this thread's SSE control word.
    unsafe { core::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack)) };
    csr
}

#[cfg(not(target_arch = "x86_64"))]
fn mxcsr() -> u32 {
    0
}

/// Records what the hook left this thread, to be read back by thread id.
fn record_thread_mxcsr() {
    let word = mxcsr();
    // SAFETY: a plain query of the calling thread.
    let id = unsafe { GetCurrentThreadId() };
    let slot = MXCSR_NEXT.fetch_add(1, Ordering::SeqCst) as usize % MXCSR_SLOTS;
    // The word first, then the id: a reader that finds the id also sees the
    // word stored before it.
    MXCSR_WORDS[slot].store(word, Ordering::SeqCst);
    MXCSR_IDS[slot].store(id, Ordering::SeqCst);
}

/// Entry point for a thread the test starts with a raw `CreateThread`: its
/// start routine lies in this image, which is how the loader tells a title
/// thread from a host one. The word the hook gave it is recorded by this
/// image's TLS callback (the hook sends the attach notice right after
/// setting the mode); this routine only has to run.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn probe_read_mxcsr(_: *mut c_void) -> u32 {
    0
}

/// The MXCSR word thread `thread` had when this image heard its attach
/// notice, or 0 if no notice for it is still recorded.
#[unsafe(no_mangle)]
pub extern "system" fn probe_thread_mxcsr(thread: u32) -> u32 {
    for slot in 0..MXCSR_SLOTS {
        if MXCSR_IDS[slot].load(Ordering::SeqCst) == thread {
            return MXCSR_WORDS[slot].load(Ordering::SeqCst);
        }
    }
    0
}

static TLS_THREAD_STARTS: AtomicU32 = AtomicU32::new(0);
static MAIN_THREAD_STARTS: AtomicU32 = AtomicU32::new(0);
static DETACHES: AtomicU32 = AtomicU32::new(0);

/// The order the loader gave the two `DLL_PROCESS_*` notices: each of the
/// pair takes the next number, `DllMain` and the TLS callback each recording
/// the one it took. Read back through `probe_notice_order`.
static ATTACH_SEQUENCE: AtomicU32 = AtomicU32::new(0);
static DETACH_SEQUENCE: AtomicU32 = AtomicU32::new(0);
static DLLMAIN_ATTACH_ORDER: AtomicU32 = AtomicU32::new(0);
static TLS_ATTACH_ORDER: AtomicU32 = AtomicU32::new(0);
static DLLMAIN_DETACH_ORDER: AtomicU32 = AtomicU32::new(0);
static TLS_DETACH_ORDER: AtomicU32 = AtomicU32::new(0);

/// The next number of a `DLL_PROCESS_*` pair: 1 for the notice the loader
/// sends first, 2 for the one after it.
fn take(sequence: &AtomicU32) -> u32 {
    sequence.fetch_add(1, Ordering::SeqCst) + 1
}

/// A TLS callback, as titles have: counts thread starts and records where
/// the loader put it beside `DllMain` on the process notices.
unsafe extern "system" fn on_thread(_: *mut c_void, reason: u32, _: *mut c_void) {
    if reason == DLL_THREAD_ATTACH {
        TLS_THREAD_STARTS.fetch_add(1, Ordering::Relaxed);
        record_thread_mxcsr();
    }
    if reason == DLL_PROCESS_ATTACH {
        TLS_ATTACH_ORDER.store(take(&ATTACH_SEQUENCE), Ordering::SeqCst);
    }
    if reason == DLL_PROCESS_DETACH {
        TLS_DETACH_ORDER.store(take(&DETACH_SEQUENCE), Ordering::SeqCst);
    }
}

#[used]
#[unsafe(link_section = ".CRT$XLB")]
static ON_THREAD: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = on_thread;

/// The thread `DllMain` starts and waits for on process attach: its id, and
/// the notices it heard (`DLL_THREAD_ATTACH`, `DLL_THREAD_DETACH`).
static WORKER: AtomicU32 = AtomicU32::new(0);
static WORKER_ATTACHED: AtomicU32 = AtomicU32::new(0);
static WORKER_DETACHED: AtomicU32 = AtomicU32::new(0);
static WORKER_DONE: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn worker(_: *mut c_void) -> u32 {
    0
}

/// Starts a thread from inside `DllMain` and waits for it, as title code
/// does from its own attach: the notices for that thread arrive while the
/// image's attach is still running.
fn spawn_and_wait() {
    let mut id = 0;
    // SAFETY: a plain thread of this process; its entry only returns.
    let thread = unsafe {
        CreateThread(
            std::ptr::null(),
            0,
            Some(worker),
            std::ptr::null_mut(),
            CREATE_SUSPENDED,
            &mut id,
        )
    };
    if thread.is_null() {
        return;
    }
    // The id is known before the thread can run, so the notices it causes
    // are told apart from every other thread's.
    WORKER.store(id, Ordering::SeqCst);
    // SAFETY: the thread created suspended above.
    unsafe {
        ResumeThread(thread);
        WaitForSingleObject(thread, INFINITE);
        CloseHandle(thread);
    }
    WORKER_DONE.store(1, Ordering::SeqCst);
}

/// Called by the CRT's DLL entry point: counts thread starts, calls an
/// import the resolver overrides (as title code calls our runtime), and on
/// process attach starts and waits for a thread of its own.
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_: *mut c_void, reason: u32, _: *mut c_void) -> i32 {
    // SAFETY: a plain query of the calling thread.
    let me = unsafe { GetCurrentThreadId() };
    if reason == DLL_PROCESS_ATTACH {
        DLLMAIN_ATTACH_ORDER.store(take(&ATTACH_SEQUENCE), Ordering::SeqCst);
        spawn_and_wait();
    }
    if reason == DLL_THREAD_ATTACH {
        MAIN_THREAD_STARTS.fetch_add(1, Ordering::Relaxed);
        if me == WORKER.load(Ordering::SeqCst) {
            WORKER_ATTACHED.store(1, Ordering::SeqCst);
        }
        unsafe { GetTickCount() };
    }
    if reason == DLL_THREAD_DETACH && me == WORKER.load(Ordering::SeqCst) {
        WORKER_DETACHED.store(1, Ordering::SeqCst);
    }
    if reason == DLL_PROCESS_DETACH {
        DLLMAIN_DETACH_ORDER.store(take(&DETACH_SEQUENCE), Ordering::SeqCst);
        DETACHES.fetch_add(1, Ordering::Relaxed);
    }
    1
}

/// `DLL_PROCESS_DETACH` notices seen by `DllMain`.
#[unsafe(no_mangle)]
pub extern "system" fn probe_detaches() -> u32 {
    DETACHES.load(Ordering::Relaxed)
}

/// The order the loader gave the process notices, one byte each: bits 24-31
/// `DllMain` on attach, 16-23 the TLS callback on attach, 8-15 `DllMain` on
/// detach, 0-7 the TLS callback on detach. Each byte is 1 for the notice the
/// loader sent first and 2 for the one it sent after it.
#[unsafe(no_mangle)]
pub extern "system" fn probe_notice_order() -> u32 {
    u32::from(DLLMAIN_ATTACH_ORDER.load(Ordering::SeqCst)) << 24
        | u32::from(TLS_ATTACH_ORDER.load(Ordering::SeqCst)) << 16
        | u32::from(DLLMAIN_DETACH_ORDER.load(Ordering::SeqCst)) << 8
        | u32::from(TLS_DETACH_ORDER.load(Ordering::SeqCst))
}

/// Thread starts seen by the TLS callback (high half) and `DllMain` (low).
#[unsafe(no_mangle)]
pub extern "system" fn probe_thread_starts() -> u64 {
    // SAFETY: reading our own static keeps the linker from dropping it.
    unsafe { std::ptr::from_ref(&ON_THREAD).read_volatile() };
    u64::from(TLS_THREAD_STARTS.load(Ordering::Relaxed)) << 32
        | u64::from(MAIN_THREAD_STARTS.load(Ordering::Relaxed))
}

/// The thread `DllMain` started on attach: whether its `DLL_THREAD_ATTACH`
/// (high half) and `DLL_THREAD_DETACH` (low) arrived before it was joined.
#[unsafe(no_mangle)]
pub extern "system" fn probe_dllmain_thread() -> u64 {
    u64::from(WORKER_ATTACHED.load(Ordering::SeqCst)) << 32
        | u64::from(WORKER_DETACHED.load(Ordering::SeqCst))
}

/// Whether `DllMain` had created and waited for that thread on attach.
#[unsafe(no_mangle)]
pub extern "system" fn probe_dllmain_thread_done() -> u32 {
    WORKER_DONE.load(Ordering::SeqCst)
}
