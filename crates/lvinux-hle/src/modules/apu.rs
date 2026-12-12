//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out,
//! and its sample-rate converter (Opus decoded then converted, or float PCM
//! converted), driven by a pitch that ramps toward a target.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. By default each command is decoded when it is queued, so its
//! result is ready at once; the order of results is the order of commands.
//!
//! Decoding can instead run on a pool of worker threads, as the console's
//! decoder works beside the title's CPU: `LVINUX_APU_POOL` (on unless `0`;
//! a switch `LVINUX_AB` names is read on every connect through the public
//! [`lvinux_gpu::ab_pick`], so its phase is followed, and otherwise the
//! variable is read once) with `LVINUX_APU_THREADS` (default 4, clamped to
//! 1..=16). A stream's commands run one at a time in FIFO order on its
//! worker; only a pool with no worker for the stream (it could not start)
//! runs them on the title's thread, where nothing of that stream is queued.
//! Results are still dequeued in the order the commands were queued; a
//! result not finished yet returns [`PENDING_RESULTS`]. Setting
//! `LVINUX_APU_POOL=0` decodes when queued, as before, and a pool that cannot
//! start falls back to that per command. Unit tests run in one process, where
//! the switch cannot be set per test, so a test connection starts synchronous
//! and turns its own pool on.
//!
//! The decode pool is ported from MiniXS
//! (`crates/larp-hle/src/modules/apu.rs:10-16,233-246`, see
//! `target/forks-audit/minixs/report.md`), which cites MiniVI Wave 8B
//! (`1193611`) / `ReTerryDavis/ReVIctory` PR `#37` (`073fc17`,
//! `GPL-3.0-or-later`).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds (`XApuProcessType`).
const DECODE_OPUS: u32 = 1;
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command options: signal the connection's event when the result is ready;
/// give out converted frames without waiting for a whole output; (with a
/// reset) reset the decoder only.
const SIGNAL: u32 = 1;
const FLUSH: u32 = 2;
const RESET_DECODER: u32 = 4;
/// Connect options.
const DEINTERLEAVED_INPUT: u32 = 2;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    /// `XApuProcessType`, and the frames of each converted output.
    process: u32,
    chunk: usize,
    /// Decode on the worker pool ([`asynchronous`]), else when queued.
    asynchronous: bool,
    shared: Arc<Shared>,
    state: Mutex<State>,
}

/// What a connection's commands share with the decode workers.
struct Shared {
    /// The connection's address, a diagnostic log key only (never dereferenced).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    connection_addr: usize,
    /// The result event as a `HANDLE` value, 0 for none.
    event: usize,
    /// One state per stream; a stream's commands run on one worker
    /// (`stream % threads`) in the order they were queued, so its lock is
    /// never contended.
    streams: Vec<Mutex<Option<Stream>>>,
    /// `(slot, signal)` pairs in queue order, mirroring [`State::results`]
    /// when there is an event, so `SetEvent` fires only once the finished FIFO
    /// prefix covers a command that asked for it. Never held across a decode
    /// or a send.
    pending_signals: Mutex<VecDeque<(Arc<Slot>, bool)>>,
    /// Commands queued and not yet finished.
    in_flight: AtomicU32,
}

struct State {
    /// Commands queued and not yet dequeued, per stream.
    queued: Vec<u32>,
    /// One slot per command not yet dequeued, in the order the commands were
    /// queued; a result is taken only once the slot at the front is finished.
    results: VecDeque<Arc<Slot>>,
    commands: u32,
    dequeued: u32,
}

/// One command's result, published once the command has finished.
struct Slot {
    done: AtomicBool,
    result: Mutex<ApuResult>,
}

impl Slot {
    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
}

/// A command as a decode worker executes it.
enum Command {
    Activate { channels: u32, start_pitch: f32 },
    Deactivate,
    Reset { decoder_only: bool },
    Notify,
    Process(Process),
    /// The queue and ordering seam: a test command whose work is a closure.
    #[cfg(test)]
    Probe(Arc<dyn Fn() + Send + Sync>),
}

struct Job {
    shared: Arc<Shared>,
    options: u32,
    process: u32,
    chunk: usize,
    stream: usize,
    command: Command,
    slot: Arc<Slot>,
}

// SAFETY: a process command's pointers are into the connection's memory, which
// `XApuDisconnect` frees only once `shared.in_flight` reaches zero.
unsafe impl Send for Job {}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// `LVINUX_APU_POOL`, for a new connection. A switch `LVINUX_AB` names is read
/// on every connect, so its phase bit is followed while the title runs; the
/// variable itself is on unless exactly `0`. Unit tests run in one process,
/// where a process-wide switch cannot be set per test, so a test connection
/// starts synchronous and the tests that exercise the pool turn it on for
/// their own connection.
fn asynchronous() -> bool {
    // This crate cannot call [`lvinux_gpu::toggled!`]: the macro names
    // `lvinux-gpu`'s private `ab` module and expands only without diagnostics
    // outside that crate. `ab_pick` is the public same rule, as
    // `kernel::title_slow_spread` uses it, and stays outside the `OnceLock` so
    // an A/B build follows the switch's phase.
    #[cfg(all(windows, any(feature = "ab", feature = "diagnostics")))]
    if let Some(on) = lvinux_gpu::ab_pick("LVINUX_APU_POOL") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !cfg!(test) && pool_from(std::env::var_os("LVINUX_APU_POOL").as_deref());
        tracing::info!(
            on,
            threads = threads(),
            "audio decoder: Opus decode pool (LVINUX_APU_POOL)"
        );
        on
    })
}

/// The variable's own rule: on when unset, off only for exactly `0`.
fn pool_from(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

/// `LVINUX_APU_THREADS` (default 4, clamped to 1..=16).
fn threads() -> usize {
    threads_from(std::env::var("LVINUX_APU_THREADS").ok().as_deref())
}

fn threads_from(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).map_or(4, |n| n.clamp(1, 16))
}

/// A pool of decode workers: a command goes to `stream % workers`, so one
/// stream's commands run one at a time in queue order. The queues are
/// unbounded: the title-visible per-stream cap (`commands_per_stream`) bounds
/// a connection's outstanding commands, so a job comes back only when the
/// pool has no worker for its stream, never for want of room.
struct WorkerPool {
    senders: Vec<Mutex<Option<Sender<Job>>>>,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl WorkerPool {
    fn new(count: usize) -> WorkerPool {
        let count = count.max(1);
        let mut senders = Vec::with_capacity(count);
        let mut handles = Vec::with_capacity(count);
        for worker in 0..count {
            let (sender, receiver) = channel::<Job>();
            let spawned = std::thread::Builder::new()
                .name(format!("lvinux-apu-{worker}"))
                .spawn(move || {
                    while let Ok(job) = receiver.recv() {
                        run_job(job);
                    }
                });
            match spawned {
                Ok(handle) => {
                    senders.push(Mutex::new(Some(sender)));
                    handles.push(handle);
                }
                Err(error) => {
                    tracing::warn!(error = %error, worker, "audio decoder: worker thread not started");
                    senders.push(Mutex::new(None));
                }
            }
        }
        WorkerPool { senders, handles: Mutex::new(handles) }
    }

    /// Queues a job for its stream's worker. The channel is unbounded, so a
    /// live worker always takes it; the job comes back only when the pool has
    /// no worker for the stream, and the caller runs it there. That is
    /// order-safe: with no worker, nothing of the stream is queued.
    fn submit(&self, stream: usize, job: Job) -> Result<(), Job> {
        let sender = self.senders[stream % self.senders.len()]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match sender {
            Some(sender) => sender.send(job).map_err(|error| error.0),
            None => Err(job),
        }
    }

    /// Stops taking work, then waits for every queued and running job: nothing
    /// is decoded after this returns.
    fn shutdown(&self) {
        for sender in &self.senders {
            let _ = sender.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        let handles = std::mem::take(&mut *self.handles.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The process-wide decode pool, made on first use. It is never dropped, so
/// process exit cannot block joining workers from a loader-locked thread.
fn workers() -> &'static WorkerPool {
    static WORKERS: OnceLock<WorkerPool> = OnceLock::new();
    WORKERS.get_or_init(|| WorkerPool::new(threads()))
}

/// Hands a job to its stream's worker; with no worker for the stream the job
/// runs here instead, as the synchronous path does.
fn dispatch(pool: &WorkerPool, stream: usize, job: Job) {
    if let Err(job) = pool.submit(stream, job) {
        run_job(job);
    }
}

/// Runs one command with panic isolation and publishes its result.
fn run_job(job: Job) {
    let Job { shared, options, process: process_kind, chunk, stream, command, slot } = job;
    let mut result = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let executed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut state = shared.streams[stream].lock().unwrap_or_else(|e| e.into_inner());
        match command {
            Command::Activate { channels, start_pitch } => {
                tracing::debug!(stream, channels, process = process_kind, "audio stream activated");
                result.error = if state.is_some() {
                    ALREADY_ACTIVE
                } else {
                    match Stream::new(process_kind, channels, start_pitch) {
                        Some(activated) => {
                            *state = Some(activated);
                            S_OK
                        }
                        None => E_INVALIDARG,
                    }
                };
            }
            Command::Deactivate => {
                *state = None;
                #[cfg(feature = "diagnostics")]
                opus_log(shared.connection_addr as *const Connection, stream, None);
            }
            Command::Reset { decoder_only } => {
                if let Some(stream) = state.as_mut() {
                    stream.reset(decoder_only);
                }
            }
            Command::Notify => {}
            Command::Process(command) => {
                match state.as_mut() {
                    Some(Stream { decoder: Some(decoder), converter: None, .. }) => {
                        process(decoder, options, &command, &mut result);
                    }
                    Some(stream) => stream.convert(options, chunk, &command, &mut result),
                    None => result.error = INVALID_STREAM,
                }
                #[cfg(feature = "diagnostics")]
                opus_log(shared.connection_addr as *const Connection, stream, Some(result.frames));
            }
            #[cfg(test)]
            Command::Probe(probe) => probe(),
        }
    }));
    if executed.is_err() {
        tracing::error!(stream, "audio decoder: panic while executing a command");
        result.error = E_FAIL;
    }
    *slot.result.lock().unwrap_or_else(|e| e.into_inner()) = result;
    slot.done.store(true, Ordering::Release);
    if shared.event != 0 {
        let mut signal = false;
        {
            let mut pending = shared.pending_signals.lock().unwrap_or_else(|e| e.into_inner());
            while pending.front().is_some_and(|(slot, _)| slot.is_done()) {
                if let Some((_, asked)) = pending.pop_front() {
                    signal |= asked;
                }
            }
        }
        if signal {
            // SAFETY: the connection's event; it is closed only once every
            // in-flight job has finished (`XApuDisconnect`).
            unsafe { SetEvent(shared.event as HANDLE) };
        }
    }
    shared.in_flight.fetch_sub(1, Ordering::AcqRel);
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    // Converted outputs come in one of these sizes; decoding alone has none.
    match (input.process, input.frames_per_output) {
        (DECODE_OPUS, 0) => {}
        (DECODE_CONVERT_OPUS | CONVERT_PCM, 256 | 480 | 512 | 960 | 1024) => {}
        (DECODE_OPUS | DECODE_CONVERT_OPUS | CONVERT_PCM, _) => return E_INVALIDARG,
        (process, _) => {
            tracing::warn!(process, "audio decoder: unknown processing kind");
            return E_NOTIMPL;
        }
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let shared = Arc::new(Shared {
        connection_addr: 0,
        event: event as usize,
        streams: (0..streams).map(|_| Mutex::new(None)).collect(),
        pending_signals: Mutex::new(VecDeque::new()),
        in_flight: AtomicU32::new(0),
    });
    let mut connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        process: input.process,
        chunk: input.frames_per_output as usize,
        asynchronous: asynchronous(),
        shared,
        state: Mutex::new(State {
            queued: vec![0; streams],
            results: VecDeque::new(),
            commands: 0,
            dequeued: 0,
        }),
    });
    // The address is only a diagnostic key (see `opus_log`), known once the
    // connection stops moving.
    let address = (&*connection) as *const Connection as usize;
    if let Some(shared) = Arc::get_mut(&mut connection.shared) {
        shared.connection_addr = address;
    }
    let connection = Box::into_raw(connection);
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(connection);
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XApuConnect`; disconnected once.
    let connection = unsafe { Box::from_raw(handle) };
    disconnect(connection, std::time::Duration::from_secs(5));
    S_OK
}

/// Waits up to `wait` for every in-flight command: true once none is running.
fn settle(shared: &Shared, wait: std::time::Duration) -> bool {
    let started = std::time::Instant::now();
    let mut spins = 0u32;
    while shared.in_flight.load(Ordering::Acquire) != 0 {
        if started.elapsed() > wait {
            return false;
        }
        spins = spins.saturating_add(1);
        if spins <= 64 {
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }
    true
}

/// Ends a connection. Commands already queued write into the connection's
/// memory and may signal its event, so both are released only once every one
/// has finished; a command still running after `wait` keeps the connection
/// (leaked) rather than having the memory and event freed under it.
fn disconnect(connection: Box<Connection>, wait: std::time::Duration) {
    if !settle(&connection.shared, wait) {
        tracing::warn!(
            "audio decoder: commands still running at disconnect; keeping connection memory"
        );
        std::mem::forget(connection);
        return;
    }
    if !connection.event.is_null() {
        // SAFETY: our event, and no worker can signal it once `in_flight` is 0.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let mut state = lock(connection);
    let stream = id.stream as usize;
    if stream >= state.queued.len() {
        return INVALID_STREAM;
    }
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let command = match id.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this struct.
            let activate = unsafe { command.cast::<Activate>().read_unaligned() };
            Command::Activate { channels: activate.channels, start_pitch: activate.start_pitch }
        }
        DEACTIVATE => Command::Deactivate,
        RESET => Command::Reset { decoder_only: id.options & RESET_DECODER != 0 },
        NOTIFY => Command::Notify,
        // SAFETY: a process command is this struct.
        PROCESS => Command::Process(unsafe { command.cast::<Process>().read_unaligned() }),
        _ => return INVALID_COMMAND,
    };
    let slot = Arc::new(Slot {
        done: AtomicBool::new(false),
        result: Mutex::new(ApuResult {
            id,
            state: 0,
            state_data: 0,
            usec: 0,
            error: S_OK,
            frames: 0,
            output_length: 0,
            output: std::ptr::null_mut(),
            pitch: 1.0,
            input_length: 0,
            input: std::ptr::null(),
        }),
    });
    let signal = id.options & SIGNAL != 0;
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(slot.clone());
    if connection.shared.event != 0 {
        connection
            .shared
            .pending_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((slot.clone(), signal));
    }
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    let job = Job {
        shared: connection.shared.clone(),
        options: connection.options,
        process: connection.process,
        chunk: connection.chunk,
        stream,
        command,
        slot,
    };
    connection.shared.in_flight.fetch_add(1, Ordering::AcqRel);
    // Keep `state` locked across submission so the worker's queue order
    // matches the result queue's order across concurrent submitters; workers
    // never take this lock. The worker queue is unbounded, so submission
    // never waits and a queued command cannot be overtaken; only a stream
    // with no worker at all (the pool could not start) decodes here, as the
    // synchronous path does.
    if connection.asynchronous {
        dispatch(workers(), stream, job);
    } else {
        run_job(job);
    }
    drop(state);
    S_OK
}

/// An active stream: its Opus decoder (decoding kinds) and its converter
/// (converting kinds).
struct Stream {
    decoder: Option<OpusDecoder>,
    converter: Option<Converter>,
}

impl Stream {
    fn new(process: u32, channels: u32, start_pitch: f32) -> Option<Stream> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let channels = channels as usize;
        let decoder = match process {
            CONVERT_PCM => None,
            _ => Some(OpusDecoder::new(48_000, channels).ok()?),
        };
        let converter = (process != DECODE_OPUS).then(|| Converter::new(channels, start_pitch));
        Some(Stream { decoder, converter })
    }

    /// Back to as activated: the decoder and the converter, or with
    /// `XApuCommandOptions::Decoder` the decoder only.
    fn reset(&mut self, decoder_only: bool) {
        if let Some(d) = &mut self.decoder {
            let _ = d.reset_state();
        }
        if let Some(c) = &mut self.converter
            && !decoder_only
        {
            c.reset();
        }
    }

    /// One command of a converting kind: its frames (an Opus packet decoded,
    /// from `first_frame` on and at most `frame_count`, or the title's float
    /// PCM) go into the converter, and a whole output of converted frames
    /// comes out once there is one (all there is, with `Flush`).
    fn convert(&mut self, options: u32, chunk: usize, command: &Process, result: &mut ApuResult) {
        let Some(converter) = &mut self.converter else {
            result.error = INVALID_STREAM;
            return;
        };
        let channels = converter.channels;
        let (input, input_length) = (command.input, command.input_length);
        let (output, output_length) = (command.output, command.output_length);
        (result.input, result.input_length, result.output) = (input, input_length, output);
        if input.is_null() || output.is_null() {
            result.error = E_INVALIDARG;
            return;
        }
        // SAFETY: the title's input in its connection memory.
        let bytes = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
        let frames: Vec<f32> = match &mut self.decoder {
            Some(decoder) => {
                let mut pcm = vec![0f32; MAX_FRAMES * channels];
                let Ok(decoded) = decoder.decode(bytes, MAX_FRAMES, &mut pcm) else {
                    result.error = BAD_PACKET;
                    return;
                };
                let first = (command.first_frame as usize).min(decoded);
                let count = (decoded - first).min(command.frame_count as usize);
                pcm[first * channels..(first + count) * channels].to_vec()
            }
            None => {
                let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                let count = samples.len() / channels;
                if options & DEINTERLEAVED_INPUT != 0 && channels == 2 {
                    (0..count).flat_map(|i| [samples[i], samples[count + i]]).collect()
                } else {
                    samples[..count * channels].to_vec()
                }
            }
        };
        let unconverted_before = converter.input.len() / channels;
        converter.input.extend_from_slice(&frames);
        let used = converter.run(command.target_pitch, command.pitch_ramp);
        let used_here = used.min(unconverted_before + frames.len() / channels);

        let deinterleaved = options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;
        let ready = converter.output.len() / channels;
        let flush = command.id.options & FLUSH != 0;
        let mut give = if ready >= chunk { chunk } else if flush { ready } else { 0 };
        // Room: a deinterleaved output has its second channel at `chunk`.
        let room = output_length as usize / 4;
        give = give.min(if deinterleaved { room.saturating_sub(chunk).min(chunk) } else { room / channels });
        let out: Vec<f32> = converter.output.drain(..give * channels).collect();
        // SAFETY: inside the title's output buffer of `output_length` bytes
        // (checked against `room` above), written as bytes: it need not be
        // aligned.
        let write = |at: usize, v: f32| unsafe { output.add(at * 4).cast::<[u8; 4]>().write_unaligned(v.to_le_bytes()) };
        for i in 0..give {
            if deinterleaved {
                write(i, out[2 * i]);
                write(chunk + i, out[2 * i + 1]);
            } else {
                for c in 0..channels {
                    write(i * channels + c, out[i * channels + c]);
                }
            }
        }
        let left = converter.output.len() / channels;
        result.frames = give as u32;
        result.output_length = match (give, deinterleaved) {
            (0, _) => 0,
            (_, true) => ((chunk + give) * 4) as u32,
            _ => (give * channels * 4) as u32,
        };
        result.pitch = converter.pitch;
        result.state = (u32::from(give > 0) * OUTPUT_READY)
            | if left >= chunk { MORE_OUTPUT_AVAILABLE } else { NEED_MORE_INPUT };
        // As u16s: converted frames kept, input frames converted by this
        // command, an internal value, input frames kept unconverted.
        let kept = (converter.input.len() / channels) as u64;
        result.state_data = (left as u64).min(0xffff) | (used_here as u64).min(0xffff) << 16 | kept.min(0xffff) << 48;
    }
}

/// `XApuStateOptions`.
const OUTPUT_READY: u32 = 1;
const NEED_MORE_INPUT: u32 = 2;
const MORE_OUTPUT_AVAILABLE: u32 = 4;

/// The pitches the converter takes (1/8 to 8/1).
const PITCHES: std::ops::RangeInclusive<f32> = 0.125..=8.0;

/// A stream's sample-rate converter: `pitch` input frames per output frame,
/// read between neighbouring input frames (linear), the pitch moving toward
/// each command's target by its ramp rate per output frame.
struct Converter {
    channels: usize,
    start_pitch: f32,
    pitch: f32,
    /// Input frames not used up yet (interleaved), and where in them the
    /// next output frame is read.
    input: Vec<f32>,
    pos: f64,
    /// Converted frames not given out yet (interleaved).
    output: VecDeque<f32>,
}

impl Converter {
    fn new(channels: usize, start_pitch: f32) -> Converter {
        let start_pitch = if start_pitch.is_finite() { start_pitch.clamp(*PITCHES.start(), *PITCHES.end()) } else { 1.0 };
        Converter { channels, start_pitch, pitch: start_pitch, input: Vec::new(), pos: 0.0, output: VecDeque::new() }
    }

    fn reset(&mut self) {
        *self = Converter::new(self.channels, self.start_pitch);
    }

    /// Converts as far as the input reaches (an output frame needs the
    /// input frame after its position); the input frames used up.
    // shortcut: linear interpolation, not the hardware's filter.
    fn run(&mut self, target: f32, ramp: f32) -> usize {
        let channels = self.channels;
        let frames = self.input.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { self.pitch };
        let ramp = ramp.abs();
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (self.input[i * channels + c], self.input[(i + 1) * channels + c]);
                self.output.push_back(a + (b - a) * t);
            }
            self.pos += f64::from(self.pitch);
            // No ramp: straight to the target.
            self.pitch = if ramp == 0.0 {
                target
            } else if self.pitch < target {
                (self.pitch + ramp).min(target)
            } else {
                (self.pitch - ramp).max(target)
            };
        }
        let used = (self.pos as usize).min(frames);
        self.input.drain(..used * channels);
        self.pos -= used as f64;
        used
    }
}

/// `LVINUX_VOICE_LOG=<ms>`: every `ms`, a line per active stream with the
/// frames decoded for it since it was activated (`None`: deactivated).
#[cfg(feature = "diagnostics")]
fn opus_log(connection: *const Connection, stream: usize, frames: Option<u32>) {
    use std::collections::BTreeMap;
    use std::time::Instant;
    type Log = (Option<Instant>, BTreeMap<(usize, usize), u64>);
    static LOG: Mutex<Log> = Mutex::new((None, BTreeMap::new()));
    let Some(ms) = super::audio::voice_log_ms() else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let key = (connection as usize, stream);
    let Some(frames) = frames else {
        log.1.remove(&key);
        return;
    };
    *log.1.entry(key).or_default() += u64::from(frames);
    if log.0.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    log.0 = Some(Instant::now());
    for (&(connection, stream), &frames) in &log.1 {
        tracing::info!(
            connection = format_args!("{connection:#x}"),
            stream,
            frames,
            "Opus stream position"
        );
    }
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(decoder: &mut OpusDecoder, options: u32, command: &Process, result: &mut ApuResult) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    let mut pcm = vec![0f32; MAX_FRAMES * channels];
    let decoded = match decoder.decode(packet, MAX_FRAMES, &mut pcm) {
        Ok(n) => n,
        Err(_) => {
            result.error = BAD_PACKET;
            return;
        }
    };
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm[first * channels..(first + frames) * channels];
    let bytes = frames * channels * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let mut state = lock(unsafe { &*handle });
    if !state.results.front().is_some_and(|slot| slot.is_done()) {
        return PENDING_RESULTS;
    }
    let Some(slot) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    let result = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    state.results.iter().take_while(|slot| slot.is_done()).count() as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    #[test]
    fn the_converter_follows_its_pitch() {
        // Pitch 1: the input as it is (behind by the one frame it needs).
        let mut c = Converter::new(1, 1.0);
        c.input.extend((0..100).map(|i| i as f32));
        assert_eq!(c.run(1.0, 0.0), 99);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), (0..99).map(|i| i as f32).collect::<Vec<_>>());
        // Pitch 2: every other frame; half as many.
        let mut c = Converter::new(2, 2.0);
        c.input.extend((0..200).flat_map(|i| [i as f32, -(i as f32)]));
        c.run(2.0, 0.0);
        assert_eq!(c.output.len() / 2, 100);
        assert_eq!((c.output[2], c.output[3]), (2.0, -2.0));
        // Pitch 0.5: between frames, twice as many.
        let mut c = Converter::new(1, 0.5);
        c.input.extend([0.0, 1.0, 2.0]);
        c.run(0.5, 0.0);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), [0.0, 0.5, 1.0, 1.5]);
        // A ramp moves the pitch by its rate per output frame, up to the target.
        let mut c = Converter::new(1, 1.0);
        c.input.extend(std::iter::repeat_n(0.0, 50));
        c.run(1.5, 0.01);
        assert!((c.pitch - 1.4).abs() < 0.02 || c.pitch == 1.5, "{}", c.pitch);
        c.input.extend(std::iter::repeat_n(0.0, 500));
        c.run(1.5, 0.01);
        assert_eq!(c.pitch, 1.5);
        // Pitches outside 1/8 to 8 are taken to the nearest.
        assert_eq!(Converter::new(1, 20.0).pitch, 8.0);
    }

    fn connect(process: u32, chunk: u32, options: u32) -> (*mut Connection, *mut u8) {
        let input = ConnectInput { process, streams: 2, commands_per_stream: 4, memory: 0x4_0000, frames_per_output: chunk, options };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        (handle, output.memory.cast())
    }

    fn run(handle: *mut Connection, command: *const CommandId) -> ApuResult {
        assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        unsafe { result.assume_init() }
    }

    fn activate(stream: u32, channels: u32, pitch: f32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: pitch,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        }
    }

    /// Float PCM converted at pitch 1 comes out in whole outputs of the
    /// connection's size, the rest kept; `Flush` gives out what there is.
    #[test]
    fn pcm_converts_in_whole_outputs() {
        // A converting kind needs an output size; decoding alone has none.
        let bad = ConnectInput { process: CONVERT_PCM, streams: 1, commands_per_stream: 1, memory: 0x1000, frames_per_output: 300, options: 0 };
        let mut out = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut h = std::ptr::null_mut();
        assert_eq!(XApuConnect(&bad, &mut out, &mut h), E_INVALIDARG);

        for deinterleaved in [false, true] {
            let options = if deinterleaved { DEINTERLEAVED_OUTPUT } else { 0 };
            let (handle, base) = connect(CONVERT_PCM, 256, options);
            let start = activate(0, 2, 1.0);
            let error = run(handle, (&raw const start).cast()).error;
            assert_eq!(error, S_OK);
            // 200 stereo frames: left counts up, right down.
            let frames = 200usize;
            let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4) };
            let mut command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: frames as u32,
                input_length: (samples.len() * 4) as u32,
                input: base,
                output_length: 256 * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            // 199 converted: less than an output, kept.
            let first = run(handle, (&raw const command).cast());
            let (error, given, state, data) = (first.error, first.frames, first.state, first.state_data);
            assert_eq!((error, given, state & NEED_MORE_INPUT), (S_OK, 0, NEED_MORE_INPUT));
            assert_eq!(data & 0xffff, 199, "converted and kept");
            // 399 converted: one output of 256 frames, 143 kept.
            let second = run(handle, (&raw const command).cast());
            let (given, state, data) = (second.frames, second.state, second.state_data);
            assert_eq!((given, state & OUTPUT_READY), (256, OUTPUT_READY));
            assert_eq!(data & 0xffff, 143);
            // SAFETY: the output just written.
            let pcm = unsafe { std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 512) };
            let frame = |i: usize| if deinterleaved { (pcm[i], pcm[256 + i]) } else { (pcm[2 * i], pcm[2 * i + 1]) };
            for i in [0, 1, 199, 200, 255] {
                assert_eq!(frame(i), ((i % 200) as f32, -((i % 200) as f32)), "frame {i}");
            }
            // Flush: the 143 kept (and what this command adds) at once.
            command.id.options = FLUSH;
            command.input_length = 0;
            let flushed = run(handle, (&raw const command).cast());
            let given = flushed.frames;
            assert_eq!(given, 143);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Opus decoded and converted at pitch 2: half the frames, in outputs.
    #[test]
    fn decoded_opus_converts_at_its_pitch() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let start = activate(1, 1, 2.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 2.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // 960 frames at pitch 2: 480 out, one whole output.
        let result = run(handle, (&raw const command).cast());
        let (error, frames, pitch) = (result.error, result.frames, result.pitch);
        assert_eq!((error, frames, pitch), (S_OK, 480, 2.0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// The result a command starts with, as [`XApuEnqueueCommand`] makes one.
    fn empty_result(kind: u32, stream: u32, sequence: u32) -> ApuResult {
        ApuResult {
            id: CommandId { kind, stream, sequence, options: 0, context: 0 },
            state: 0,
            state_data: 0,
            usec: 0,
            error: S_OK,
            frames: 0,
            output_length: 0,
            output: std::ptr::null_mut(),
            pitch: 1.0,
            input_length: 0,
            input: std::ptr::null(),
        }
    }

    /// Releases a held probe when it drops, so an assertion that panics before
    /// the test opens the gate cannot deadlock the pool's shutdown on it.
    struct Release(Arc<AtomicBool>);

    impl Drop for Release {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    fn test_shared(streams: usize) -> Arc<Shared> {
        Arc::new(Shared {
            connection_addr: 0,
            event: 0,
            streams: (0..streams).map(|_| Mutex::new(None)).collect(),
            pending_signals: Mutex::new(VecDeque::new()),
            in_flight: AtomicU32::new(0),
        })
    }

    /// A job whose work is `probe`, for the queue and ordering tests.
    fn probe_job(
        shared: &Arc<Shared>,
        stream: usize,
        sequence: u32,
        probe: impl Fn() + Send + Sync + 'static,
    ) -> (Arc<Slot>, Job) {
        let slot = Arc::new(Slot {
            done: AtomicBool::new(false),
            result: Mutex::new(empty_result(NOTIFY, stream as u32, sequence)),
        });
        shared.in_flight.fetch_add(1, Ordering::AcqRel);
        let job = Job {
            shared: shared.clone(),
            options: 0,
            process: DECODE_OPUS,
            chunk: 0,
            stream,
            command: Command::Probe(Arc::new(probe)),
            slot: slot.clone(),
        };
        (slot, job)
    }

    /// Two streams interleaved through a four-worker pool: each stream's
    /// commands run on one worker in the order they were queued. Each
    /// stream's first command holds its worker until every command is queued,
    /// so a pool that spread a stream over several workers would run the later
    /// commands first.
    #[test]
    fn the_pool_keeps_each_streams_commands_in_queue_order() {
        let pool = Arc::new(WorkerPool::new(4));
        let shared = test_shared(2);
        let open = Arc::new(AtomicBool::new(false));
        let _release = Release(open.clone());
        let order: Arc<Vec<Mutex<Vec<usize>>>> =
            Arc::new((0..2).map(|_| Mutex::new(Vec::new())).collect());
        for round in 0..16u32 {
            for stream in 0..2usize {
                let opened = open.clone();
                let order = order.clone();
                let (slot, job) = probe_job(&shared, stream, round, move || {
                    if round == 0 {
                        while !opened.load(Ordering::Acquire) {
                            std::thread::yield_now();
                        }
                    }
                    order[stream].lock().unwrap().push(round as usize);
                });
                assert!(pool.submit(stream, job).is_ok(), "submit stream {stream} round {round}");
                drop(slot);
            }
        }
        // Both workers are held by their stream's first probe, so nothing can
        // have run yet in a pool that honours a stream's worker.
        std::thread::sleep(std::time::Duration::from_millis(100));
        open.store(true, Ordering::Release);
        pool.shutdown();
        let expected: Vec<usize> = (0..16).collect();
        assert_eq!(*order[0].lock().unwrap(), expected, "stream 0 ran out of order");
        assert_eq!(*order[1].lock().unwrap(), expected, "stream 1 ran out of order");
        assert_eq!(shared.in_flight.load(Ordering::Acquire), 0, "shutdown left work in flight");
    }

    /// Shutdown waits for queued and running commands, then takes no more.
    #[test]
    fn shutdown_drains_every_queued_command_and_takes_no_more() {
        let pool = Arc::new(WorkerPool::new(2));
        let shared = test_shared(1);
        let open = Arc::new(AtomicBool::new(false));
        let _release = Release(open.clone());
        let closed = Arc::new(AtomicBool::new(false));
        let ran = Arc::new(AtomicU32::new(0));
        let late = Arc::new(AtomicU32::new(0));
        for sequence in 0..32u32 {
            let opened = open.clone();
            let closed = closed.clone();
            let ran = ran.clone();
            let late = late.clone();
            let (_, job) = probe_job(&shared, 0, sequence, move || {
                if sequence == 0 {
                    while !opened.load(Ordering::Acquire) {
                        std::thread::yield_now();
                    }
                }
                if closed.load(Ordering::Acquire) {
                    late.fetch_add(1, Ordering::AcqRel);
                }
                ran.fetch_add(1, Ordering::AcqRel);
            });
            assert!(pool.submit(0, job).is_ok(), "submit {sequence}");
        }
        let closing = pool.clone();
        let shutdown = std::thread::spawn(move || closing.shutdown());
        // Every command but the held first one has run by now; shutdown must
        // still be waiting for that one.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !shutdown.is_finished(),
            "shutdown returned while a queued command was still running"
        );
        open.store(true, Ordering::Release);
        shutdown.join().unwrap();
        closed.store(true, Ordering::Release);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(ran.load(Ordering::Acquire), 32, "shutdown lost a queued command");
        assert_eq!(late.load(Ordering::Acquire), 0, "a command ran after shutdown");
        assert_eq!(shared.in_flight.load(Ordering::Acquire), 0, "shutdown left work in flight");
        let (slot, job) = probe_job(&shared, 0, 99, || {});
        assert!(pool.submit(0, job).is_err(), "a closed pool took a command");
        assert!(!slot.is_done(), "a closed pool decoded a returned command");
    }

    /// Disconnect waits for a command already handed to a worker: its memory
    /// and event are not released under it.
    #[test]
    fn disconnect_waits_for_a_command_still_running() {
        let (handle, _base) = connect(DECODE_OPUS, 0, 0);
        // SAFETY: just created; no command has been queued.
        unsafe { (*handle).asynchronous = true };
        // SAFETY: the connection is alive until the disconnect below.
        let shared = unsafe { (*handle).shared.clone() };
        // Hold stream 0's state so its worker cannot finish the command.
        let held = shared.streams[0].lock().unwrap_or_else(|e| e.into_inner());
        let notify = id(NOTIFY, 0);
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const notify).cast(), std::ptr::null_mut()),
            S_OK
        );
        assert_eq!(shared.in_flight.load(Ordering::Acquire), 1);
        let address = handle as usize;
        let disconnected = std::thread::spawn(move || XApuDisconnect(address as *mut Connection));
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            !disconnected.is_finished(),
            "disconnect returned while a queued command was still in flight"
        );
        drop(held);
        assert_eq!(disconnected.join().unwrap(), S_OK);
        assert_eq!(
            shared.in_flight.load(Ordering::Acquire),
            0,
            "a command was still in flight after disconnect"
        );
    }

    /// A connection without the pool finishes each command as it is queued.
    #[test]
    fn without_the_pool_a_command_is_finished_when_queued() {
        let (handle, _base) = connect(DECODE_OPUS, 0, 0);
        // SAFETY: just created; no command has been queued.
        let asynchronous = unsafe { (*handle).asynchronous };
        assert!(!asynchronous, "unit tests start synchronous");
        let start = activate(0, 1, 1.0);
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const start).cast(), std::ptr::null_mut()),
            S_OK
        );
        // No sleep or poll: the result is ready as the enqueue returns.
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn the_pool_size_defaults_to_four_and_is_clamped() {
        assert_eq!(threads_from(None), 4);
        assert_eq!(threads_from(Some("1")), 1);
        assert_eq!(threads_from(Some("16")), 16);
        assert_eq!(threads_from(Some("0")), 1);
        assert_eq!(threads_from(Some("64")), 16);
        assert_eq!(threads_from(Some("four")), 4);
        assert_eq!(threads_from(Some(" 8 ")), 8);
    }

    /// The pool decodes interleaved streams to the same results, in the same
    /// order, as decoding when queued.
    #[test]
    fn the_pool_decodes_interleaved_streams_as_the_synchronous_path_does() {
        const STREAMS: u32 = 4;
        const ROUNDS: u32 = 6;
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packets = Vec::new();
        let mut buffer = [0u8; 1500];
        for round in 0..ROUNDS {
            // A different tone per round, so a swapped packet changes the samples.
            let hz = 220.0 * (round + 1) as f32;
            let tone: Vec<f32> = (0..960 * 2)
                .map(|i| ((i / 2) as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
                .collect();
            let n = encoder.encode(&tone, 960, &mut buffer).unwrap();
            packets.push(buffer[..n].to_vec());
        }

        let decode = |pool: bool| -> (Vec<(u32, u32, u32, i32, u32, u32)>, Vec<u8>) {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: STREAMS,
                commands_per_stream: ROUNDS + 1,
                memory: 0x20_0000,
                frames_per_output: 0,
                options: 0,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            // SAFETY: directly after `XApuConnect`, before any command is queued.
            unsafe { (*handle).asynchronous = pool };
            let base = output.memory.cast::<u8>();
            // Each packet at `base + round * 0x800`, each command's output at
            // `base + 0x8000 + (stream * ROUNDS + round) * 0x2000`.
            for (round, packet) in packets.iter().enumerate() {
                // SAFETY: inside the connection's memory, which holds 2 MiB.
                unsafe {
                    std::ptr::copy_nonoverlapping(packet.as_ptr(), base.add(round * 0x800), packet.len())
                };
            }
            for stream in 0..STREAMS {
                let start = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const start).cast(), std::ptr::null_mut()),
                    S_OK
                );
            }
            for round in 0..ROUNDS {
                for stream in 0..STREAMS {
                    let command = Process {
                        id: CommandId { kind: PROCESS, stream, sequence: round, options: 0, context: 0 },
                        pitch_ramp: 0.0,
                        target_pitch: 1.0,
                        first_frame: 0,
                        frame_count: 960,
                        input_length: packets[round as usize].len() as u32,
                        input: base.wrapping_add(round as usize * 0x800),
                        output_length: 960 * 2 * 4,
                        output: base.wrapping_add(
                            0x8000 + (stream as usize * ROUNDS as usize + round as usize) * 0x2000,
                        ),
                    };
                    assert_eq!(
                        XApuEnqueueCommand(handle, (&raw const command).cast(), std::ptr::null_mut()),
                        S_OK
                    );
                }
            }
            let total = (STREAMS * (ROUNDS + 1)) as usize;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut results = Vec::with_capacity(total);
            let mut pcm = Vec::new();
            while results.len() < total {
                let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
                match XApuDequeueResult(handle, result.as_mut_ptr()) {
                    S_OK => {
                        // SAFETY: written by `XApuDequeueResult`.
                        let result = unsafe { result.assume_init() };
                        results.push((
                            result.id.kind,
                            result.id.stream,
                            result.id.sequence,
                            result.error,
                            result.frames,
                            result.output_length,
                        ));
                        if result.id.kind == PROCESS {
                            // SAFETY: the command's output region of `output_length` bytes.
                            let bytes = unsafe {
                                std::slice::from_raw_parts(result.output, result.output_length as usize)
                            };
                            pcm.extend_from_slice(bytes);
                        }
                    }
                    PENDING_RESULTS => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "the pool did not finish 10 s after the last enqueue"
                        );
                        std::thread::yield_now();
                    }
                    other => panic!("dequeue {other:#x}"),
                }
            }
            assert_eq!(XApuDisconnect(handle), S_OK);
            (results, pcm)
        };

        let (sync_results, sync_pcm) = decode(false);
        let (pool_results, pool_pcm) = decode(true);
        assert_eq!(pool_results, sync_results, "different results or order through the pool");
        assert_eq!(pool_pcm, sync_pcm, "different samples through the pool");
        for stream in 0..STREAMS {
            let sequences: Vec<u32> = pool_results
                .iter()
                .filter(|result| result.0 == PROCESS && result.1 == stream)
                .map(|result| result.2)
                .collect();
            assert_eq!(
                sequences,
                (0..ROUNDS).collect::<Vec<_>>(),
                "stream {stream} decoded out of order"
            );
        }
    }

    /// A command is refused only when its stream has no worker at all; while
    /// its stream's work is queued behind another stream on the shared
    /// worker, nothing of it runs on the caller's thread, so a fallback
    /// cannot overtake queued work.
    #[test]
    fn a_fallback_never_overtakes_queued_work_on_its_stream() {
        let pool = Arc::new(WorkerPool::new(1));
        let shared = test_shared(2);
        let open = Arc::new(AtomicBool::new(false));
        let _release = Release(open.clone());
        let started = Arc::new(AtomicBool::new(false));
        let order: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        // Stream 1 holds the shared worker; stream 0's commands queue behind
        // it, so a refused stream-0 command would run here, on this thread,
        // while they wait (its stream state is not held by the worker).
        let (_, held) = probe_job(&shared, 1, 99, {
            let open = open.clone();
            let started = started.clone();
            move || {
                started.store(true, Ordering::Release);
                while !open.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
        });
        dispatch(&pool, 1, held);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !started.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "the worker did not start");
            std::thread::yield_now();
        }
        for sequence in 0..3u32 {
            let order = order.clone();
            let (_, job) = probe_job(&shared, 0, sequence, move || {
                order.lock().unwrap_or_else(|e| e.into_inner()).push(sequence);
            });
            dispatch(&pool, 0, job);
        }
        assert!(
            order.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "a command overtook queued work on its stream"
        );
        open.store(true, Ordering::Release);
        pool.shutdown();
        assert_eq!(
            *order.lock().unwrap_or_else(|e| e.into_inner()),
            vec![0u32, 1, 2],
            "a stream's commands ran out of order"
        );
        assert_eq!(shared.in_flight.load(Ordering::Acquire), 0, "work left in flight");
    }

    /// The result event fires only once the finished FIFO prefix covers a
    /// command that asked for it: a later stream finishing first stays quiet.
    #[test]
    fn the_result_event_waits_for_a_finished_signal_in_queue_order() {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let (handle, _base) = connect(DECODE_OPUS, 0, RESULT_EVENT);
        // SAFETY: the connection is alive until the disconnect below.
        let (shared, event) = unsafe { ((*handle).shared.clone(), (*handle).event) };
        assert!(!event.is_null(), "a connection that asked for a result event has none");
        let pool = WorkerPool::new(2);
        let open = Arc::new(AtomicBool::new(false));
        let _release = Release(open.clone());
        let (front, front_job) = probe_job(&shared, 0, 0, {
            let open = open.clone();
            move || {
                while !open.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
        });
        let (back, back_job) = probe_job(&shared, 1, 1, || {});
        // As `XApuEnqueueCommand` records them for a connection with an event.
        shared
            .pending_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend([(front.clone(), true), (back.clone(), true)]);
        assert!(pool.submit(0, front_job).is_ok());
        assert!(pool.submit(1, back_job).is_ok());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        // The back command finishes while the front one is held: the finished
        // prefix stops at the front, so nothing signals.
        while shared.in_flight.load(Ordering::Acquire) != 1 {
            assert!(std::time::Instant::now() < deadline, "the unheld command did not finish");
            std::thread::yield_now();
        }
        // SAFETY: the connection's event.
        assert_eq!(
            unsafe { WaitForSingleObject(event, 0) },
            WAIT_TIMEOUT,
            "a finished command signalled past an unfinished earlier one"
        );
        open.store(true, Ordering::Release);
        while shared.in_flight.load(Ordering::Acquire) != 0 {
            assert!(std::time::Instant::now() < deadline, "the held command did not finish");
            std::thread::yield_now();
        }
        // SAFETY: the connection's event.
        assert_eq!(
            unsafe { WaitForSingleObject(event, 0) },
            WAIT_OBJECT_0,
            "the finished prefix did not signal the event"
        );
        assert_eq!(XApuDisconnect(handle), S_OK);
        pool.shutdown();
    }

    /// A command that panics is published as `E_FAIL` and its slot is done:
    /// nothing stays pending, and its worker keeps its place in the queue.
    #[test]
    fn a_panicking_command_fails_as_e_fail() {
        let pool = WorkerPool::new(1);
        let shared = test_shared(1);
        let (slot, job) = probe_job(&shared, 0, 0, || panic!("probe"));
        assert!(pool.submit(0, job).is_ok());
        pool.shutdown();
        assert!(slot.is_done(), "a panicking command left its result pending");
        let error = slot.result.lock().unwrap_or_else(|e| e.into_inner()).error;
        assert_eq!(error, E_FAIL, "a panicking command was not reported as E_FAIL");
        assert_eq!(shared.in_flight.load(Ordering::Acquire), 0, "work left in flight");
    }

    /// A command the pool refuses (here its worker is already shut down) runs
    /// on the caller's thread, with its result recorded and none in flight.
    #[test]
    fn a_command_the_pool_refuses_runs_inline() {
        let pool = WorkerPool::new(1);
        pool.shutdown();
        let shared = test_shared(1);
        let (slot, job) = probe_job(&shared, 0, 0, || {});
        dispatch(&pool, 0, job);
        assert!(slot.is_done(), "a refused command was dropped");
        let error = slot.result.lock().unwrap_or_else(|e| e.into_inner()).error;
        assert_eq!(error, S_OK, "a refused command did not run to completion");
        assert_eq!(shared.in_flight.load(Ordering::Acquire), 0, "a refused command stayed in flight");
    }

    /// The result count stops at the first unfinished command: finished
    /// results behind a held one are not reported before it finishes.
    #[test]
    fn the_result_count_stops_at_the_first_unfinished_command() {
        let (handle, _base) = connect(DECODE_OPUS, 0, 0);
        // SAFETY: the connection is alive until the disconnect below.
        let shared = unsafe { (*handle).shared.clone() };
        let pool = WorkerPool::new(2);
        let open = Arc::new(AtomicBool::new(false));
        let _release = Release(open.clone());
        let (front, front_job) = probe_job(&shared, 0, 0, {
            let open = open.clone();
            move || {
                while !open.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
        });
        let (back, back_job) = probe_job(&shared, 1, 1, || {});
        // The two slots as `XApuEnqueueCommand` would have queued them.
        {
            let mut state = lock(unsafe { &*handle });
            state.results.push_back(front.clone());
            state.results.push_back(back.clone());
        }
        assert!(pool.submit(0, front_job).is_ok());
        assert!(pool.submit(1, back_job).is_ok());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !back.is_done() {
            assert!(std::time::Instant::now() < deadline, "the unheld command did not finish");
            std::thread::yield_now();
        }
        assert_eq!(
            XApuGetResultCount(handle, std::ptr::null_mut()),
            0,
            "an unfinished front result was counted"
        );
        open.store(true, Ordering::Release);
        while !front.is_done() {
            assert!(std::time::Instant::now() < deadline, "the held command did not finish");
            std::thread::yield_now();
        }
        assert_eq!(
            XApuGetResultCount(handle, std::ptr::null_mut()),
            2,
            "finished results were not counted once the front finished"
        );
        assert_eq!(XApuDisconnect(handle), S_OK);
        pool.shutdown();
    }

    /// The pool switch follows `LVINUX_APU_POOL`'s own rule: on when unset,
    /// off only for exactly `0`.
    #[test]
    fn the_pool_switch_is_on_unless_exactly_zero() {
        use std::ffi::OsStr;

        assert!(pool_from(None), "an unset switch must leave the pool on");
        for on in ["1", "2", "", "off", "00", "0 "] {
            assert!(
                pool_from(Some(OsStr::new(on))),
                "LVINUX_APU_POOL={on:?} must leave the pool on"
            );
        }
        assert!(
            !pool_from(Some(OsStr::new("0"))),
            "LVINUX_APU_POOL=0 must restore the synchronous path"
        );
    }

    /// A disconnect that gives up waiting keeps the connection alive for the
    /// command still running: its event and memory are still the worker's.
    #[test]
    fn a_timed_out_disconnect_keeps_the_connection_for_late_commands() {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let (handle, _base) = connect(DECODE_OPUS, 0, RESULT_EVENT);
        // SAFETY: the connection is alive until the disconnect below.
        let (shared, event) = unsafe { ((*handle).shared.clone(), (*handle).event) };
        let pool = WorkerPool::new(1);
        let open = Arc::new(AtomicBool::new(false));
        let _release = Release(open.clone());
        let started = Arc::new(AtomicBool::new(false));
        let (slot, job) = probe_job(&shared, 0, 0, {
            let open = open.clone();
            let started = started.clone();
            move || {
                started.store(true, Ordering::Release);
                while !open.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
        });
        shared
            .pending_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((slot.clone(), true));
        assert!(pool.submit(0, job).is_ok());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !started.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "the held command did not start");
            std::thread::yield_now();
        }
        // The production deadline is 5 s; a shorter one reaches the same
        // branch, as `XApuDisconnect` does.
        // SAFETY: made by `XApuConnect`, disconnected once.
        disconnect(unsafe { Box::from_raw(handle) }, std::time::Duration::from_millis(10));
        // The late command finishes against the kept connection: its event
        // still signals, and the connection's `Shared` was never dropped.
        open.store(true, Ordering::Release);
        pool.shutdown();
        assert_eq!(
            Arc::strong_count(&shared),
            2,
            "a timed-out disconnect dropped the connection under its commands"
        );
        // SAFETY: the connection's event, kept open by the leak above.
        assert_eq!(
            unsafe { WaitForSingleObject(event, 0) },
            WAIT_OBJECT_0,
            "the event was closed under a command still running"
        );
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ConnectInput, 24, {
            process: 0, streams: 4, commands_per_stream: 8, memory: 12, frames_per_output: 16, options: 20,
        });
        assert_layout!(ConnectOutput, 16, { memory: 0, result_event: 8 });
        assert_layout!(CommandId, 24, { kind: 0, stream: 4, sequence: 8, options: 12, context: 16 });
        assert_layout!(Activate, 56, {
            id: 0, channels: 24, init_length: 28, init: 32, start_pitch: 40, processing_length: 44,
            processing: 48,
        });
        assert_layout!(Process, 64, {
            id: 0, pitch_ramp: 24, target_pitch: 28, first_frame: 32, frame_count: 36,
            input_length: 40, input: 44, output_length: 52, output: 56,
        });
        assert_layout!(ApuResult, 80, {
            id: 0, state: 24, state_data: 28, usec: 36, error: 44, frames: 48, output_length: 52,
            output: 56, pitch: 64, input_length: 68, input: 72,
        });
    }
}
