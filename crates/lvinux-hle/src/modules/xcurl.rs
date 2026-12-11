//! `XCurl.dll`, the console's libcurl (an OS component there, not in the
//! package), as an unplugged console answers it: as `modules::net` has
//! it, nothing is reachable, so every transfer fails with
//! `CURLE_COULDNT_RESOLVE_HOST`, reported where libcurl reports it (the
//! easy call's result, the error buffer, the multi handle's done message).
//!
//! What titles keep state in works as libcurl's does: easy handles keep
//! their private pointer, URL and error buffer; string lists, escaping and
//! the URL API are real; multi handles hand out a done message per handle
//! added. MIME, forms and shares are accepted and do nothing (nothing is
//! ever sent).
//!
//! Strings handed to the title (`curl_easy_escape`, `curl_url_get`...) are
//! freed with `curl_free`, which frees ours; allocators given to
//! `curl_global_init_mem` are not used.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_void};
use std::sync::OnceLock;

use crate::{HleModule, hle_export};

type Code = c_int;
const CURLE_OK: Code = 0;
const CURLE_COULDNT_RESOLVE_HOST: Code = 6;
const CURLE_BAD_FUNCTION_ARGUMENT: Code = 43;
const CURL_ERROR_SIZE: usize = 256;

// Options and infos (XCurl.h).
const CURLOPT_URL: c_int = 10_002;
const CURLOPT_ERRORBUFFER: c_int = 10_010;
const CURLOPT_PRIVATE: c_int = 10_103;
const CURLINFO_TYPEMASK: c_int = 0xf0_0000;
const CURLINFO_STRING: c_int = 0x10_0000;
const CURLINFO_LONG: c_int = 0x20_0000;
const CURLINFO_DOUBLE: c_int = 0x30_0000;
const CURLINFO_PTR: c_int = 0x40_0000;
const CURLINFO_SOCKET: c_int = 0x50_0000;
const CURLINFO_OFF_T: c_int = 0x60_0000;
const CURLINFO_EFFECTIVE_URL: c_int = CURLINFO_STRING + 1;
const CURLINFO_PRIVATE: c_int = CURLINFO_STRING + 21;

/// What every transfer says.
const OFFLINE: &CStr = c"Could not resolve host: the console is offline";

fn text(s: *const c_char) -> Option<&'static CStr> {
    // SAFETY: the title passes a NUL-terminated string or null.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) })
}

// Strings the title frees with `curl_free`: a length prefix, then the bytes
// and a NUL.

fn give(bytes: &[u8]) -> *mut c_char {
    let mut b = Vec::with_capacity(8 + bytes.len() + 1);
    b.extend_from_slice(&(bytes.len() + 1).to_le_bytes());
    b.extend_from_slice(bytes);
    b.push(0);
    let b = Box::leak(b.into_boxed_slice());
    // SAFETY: past the 8-byte prefix of our allocation.
    unsafe { b.as_mut_ptr().add(8).cast() }
}

pub extern "C" fn curl_free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: made by `give`: the prefix holds the length after it.
    unsafe {
        let base = p.cast::<u8>().sub(8);
        let len = usize::from_le_bytes(base.cast::<[u8; 8]>().read());
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(base, 8 + len)));
    }
}

// Global state.

pub extern "C" fn curl_global_init(_flags: c_long) -> Code {
    tracing::info!("XCurl: initialized (offline: every transfer fails to resolve its host)");
    CURLE_OK
}
pub extern "C" fn curl_global_init_mem(_flags: c_long, _m: Ptr, _f: Ptr, _r: Ptr, _s: Ptr, _c: Ptr) -> Code {
    curl_global_init(0)
}
pub extern "C" fn xcurl_global_init_mem(_flags: c_long, _m: Ptr, _f: Ptr, _r: Ptr, _s: Ptr, _c: Ptr) -> Code {
    curl_global_init(0)
}
pub extern "C" fn curl_global_cleanup() {}
pub extern "C" fn xcurl_global_suspend() {}
pub extern "C" fn xcurl_global_resume() {}
pub extern "C" fn xcurl_global_set_request_limit(_limit: c_uint) {}
/// `CURLSSLSET_OK`: the one backend there is.
pub extern "C" fn curl_global_sslset(_id: c_int, _name: *const c_char, avail: *mut *const c_void) -> c_int {
    if !avail.is_null() {
        // SAFETY: the title's out parameter: an empty list.
        unsafe { avail.write(EMPTY.as_ptr().cast()) };
    }
    0
}
static EMPTY: [usize; 1] = [0];

type Ptr = *const c_void;

// Easy handles.

#[derive(Clone, Default)]
pub struct Easy {
    private: usize,
    error_buffer: usize,
    url: Option<Box<CStr>>,
}

fn easy<'a>(h: *mut Easy) -> Option<&'a mut Easy> {
    // SAFETY: a handle from `curl_easy_init` or null.
    unsafe { h.as_mut() }
}

pub extern "C" fn curl_easy_init() -> *mut Easy {
    Box::into_raw(Box::default())
}
pub extern "C" fn curl_easy_cleanup(h: *mut Easy) {
    if !h.is_null() {
        // SAFETY: made by `curl_easy_init` or `curl_easy_duphandle`.
        drop(unsafe { Box::from_raw(h) });
    }
}
pub extern "C" fn curl_easy_duphandle(h: *mut Easy) -> *mut Easy {
    easy(h).map_or(std::ptr::null_mut(), |e| Box::into_raw(Box::new(e.clone())))
}
pub extern "C" fn curl_easy_reset(h: *mut Easy) {
    if let Some(e) = easy(h) {
        *e = Easy::default();
    }
}

/// `curl_easy_setopt(handle, option, ...)`: one argument after the option,
/// a long, pointer or offset (all in the third register). The URL, the
/// private pointer and the error buffer are kept; every other option is
/// taken as libcurl takes it.
pub extern "C" fn curl_easy_setopt(h: *mut Easy, option: c_int, value: usize) -> Code {
    let Some(e) = easy(h) else {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    };
    match option {
        CURLOPT_PRIVATE => e.private = value,
        CURLOPT_ERRORBUFFER => e.error_buffer = value,
        CURLOPT_URL => e.url = text(value as *const c_char).map(Box::from),
        _ => {}
    }
    CURLE_OK
}

/// Nothing is reachable: the error buffer (if set) says so.
pub extern "C" fn curl_easy_perform(h: *mut Easy) -> Code {
    let Some(e) = easy(h) else {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    };
    fail(e)
}

/// The scheme and host of an easy handle's URL, for logs. A URL a title sets
/// can carry a user, a password, a path, a query and a fragment; only the
/// scheme and host are useful in a log line, and the rest must not reach it.
/// A URL that does not parse is logged as `unparseable`.
fn log_url(url: Option<&CStr>) -> String {
    let Some(text) = url.and_then(|url| url.to_str().ok()) else {
        return "unparseable".to_owned();
    };
    let mut parsed = Url::default();
    if parsed.parse(text, 0) != CURLUE_OK {
        return "unparseable".to_owned();
    }
    // A successful parse always stores a scheme and a host.
    let scheme = parsed.parts[1].as_deref().unwrap_or_default();
    let host = parsed.parts[5].as_deref().unwrap_or_default();
    format!("{scheme}://{host}")
}

fn fail(e: &Easy) -> Code {
    tracing::debug!(url = %log_url(e.url.as_deref()), "XCurl: transfer refused (offline)");
    if e.error_buffer != 0 {
        let message = OFFLINE.to_bytes_with_nul();
        // SAFETY: the title's buffer of `CURL_ERROR_SIZE` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(message.as_ptr(), e.error_buffer as *mut u8, message.len().min(CURL_ERROR_SIZE));
        }
    }
    CURLE_COULDNT_RESOLVE_HOST
}

/// `curl_easy_getinfo(handle, info, out)`: the private pointer and the URL
/// as set; every other info is what a transfer that never connected has
/// (0, an empty string, no list, no socket).
pub extern "C" fn curl_easy_getinfo(h: *mut Easy, info: c_int, out: *mut c_void) -> Code {
    let Some(e) = easy(h) else {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    };
    if out.is_null() {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    }
    // SAFETY: `out` has room for the info's type, as the title declares it.
    unsafe {
        match (info, info & CURLINFO_TYPEMASK) {
            (CURLINFO_PRIVATE, _) => out.cast::<usize>().write(e.private),
            (CURLINFO_EFFECTIVE_URL, _) => {
                out.cast::<*const c_char>().write(e.url.as_deref().map_or(c"".as_ptr(), CStr::as_ptr));
            }
            (_, CURLINFO_STRING) => out.cast::<*const c_char>().write(c"".as_ptr()),
            (_, CURLINFO_LONG) => out.cast::<c_long>().write(0),
            (_, CURLINFO_DOUBLE) => out.cast::<f64>().write(0.0),
            (_, CURLINFO_PTR) => out.cast::<usize>().write(0),
            (_, CURLINFO_SOCKET) => out.cast::<usize>().write(usize::MAX),
            (_, CURLINFO_OFF_T) => out.cast::<i64>().write(0),
            _ => return CURLE_BAD_FUNCTION_ARGUMENT,
        }
    }
    CURLE_OK
}

pub extern "C" fn curl_easy_strerror(code: Code) -> *const c_char {
    match code {
        CURLE_OK => c"No error",
        CURLE_COULDNT_RESOLVE_HOST => c"Couldn't resolve host name",
        CURLE_BAD_FUNCTION_ARGUMENT => c"A libcurl function was given a bad argument",
        _ => c"Error (XCurl offline)",
    }
    .as_ptr()
}

// Escaping.

fn escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b);
        } else {
            out.extend_from_slice(format!("%{b:02X}").as_bytes());
        }
    }
    out
}

fn unescape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        match (bytes[i], hex) {
            (b'%', Some(h)) => {
                out.push(u8::from_str_radix(std::str::from_utf8(h).unwrap_or("0"), 16).unwrap_or(0));
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

/// The title's `len` bytes at `s`, or up to the NUL when `len` is 0.
fn input<'a>(s: *const c_char, len: c_int) -> Option<&'a [u8]> {
    if s.is_null() {
        return None;
    }
    Some(match usize::try_from(len).unwrap_or(0) {
        0 => text(s)?.to_bytes(),
        // SAFETY: the title passes `len` bytes.
        n => unsafe { std::slice::from_raw_parts(s.cast(), n) },
    })
}

pub extern "C" fn curl_easy_escape(_h: *mut Easy, s: *const c_char, len: c_int) -> *mut c_char {
    input(s, len).map_or(std::ptr::null_mut(), |b| give(&escape(b)))
}
pub extern "C" fn curl_escape(s: *const c_char, len: c_int) -> *mut c_char {
    curl_easy_escape(std::ptr::null_mut(), s, len)
}
pub extern "C" fn curl_easy_unescape(_h: *mut Easy, s: *const c_char, len: c_int, out_len: *mut c_int) -> *mut c_char {
    let Some(b) = input(s, len) else {
        return std::ptr::null_mut();
    };
    let plain = unescape(b);
    if !out_len.is_null() {
        // SAFETY: the title's out parameter.
        unsafe { out_len.write(plain.len() as c_int) };
    }
    give(&plain)
}
pub extern "C" fn curl_unescape(s: *const c_char, len: c_int) -> *mut c_char {
    curl_easy_unescape(std::ptr::null_mut(), s, len, std::ptr::null_mut())
}

/// `curl_getdate`: dates are not parsed (-1, as for one libcurl cannot).
pub extern "C" fn curl_getdate(_s: *const c_char, _unused: *const i64) -> i64 {
    -1
}

// String lists: `struct curl_slist { char *data; struct curl_slist *next; }`.

#[repr(C)]
pub struct Slist {
    data: *mut c_char,
    next: *mut Slist,
}

pub extern "C" fn curl_slist_append(list: *mut Slist, s: *const c_char) -> *mut Slist {
    let Some(s) = text(s) else {
        return std::ptr::null_mut();
    };
    let node = Box::into_raw(Box::new(Slist { data: give(s.to_bytes()), next: std::ptr::null_mut() }));
    if list.is_null() {
        return node;
    }
    let mut at = list;
    // SAFETY: a list made by this function.
    unsafe {
        while !(*at).next.is_null() {
            at = (*at).next;
        }
        (*at).next = node;
    }
    list
}

pub extern "C" fn curl_slist_free_all(list: *mut Slist) {
    let mut at = list;
    while !at.is_null() {
        // SAFETY: a node made by `curl_slist_append`.
        let node = unsafe { Box::from_raw(at) };
        curl_free(node.data.cast());
        at = node.next;
    }
}

// MIME and forms: accepted, never sent.

pub struct Mime {
    // Boxed: each part's address is the handle the title holds, so it must
    // not move as parts are added.
    #[allow(clippy::vec_box)]
    parts: Vec<Box<u8>>,
}

pub extern "C" fn curl_mime_init(_h: *mut Easy) -> *mut Mime {
    Box::into_raw(Box::new(Mime { parts: Vec::new() }))
}
pub extern "C" fn curl_mime_free(m: *mut Mime) {
    if !m.is_null() {
        // SAFETY: made by `curl_mime_init`; its parts go with it.
        drop(unsafe { Box::from_raw(m) });
    }
}
pub extern "C" fn curl_mime_addpart(m: *mut Mime) -> *mut c_void {
    // SAFETY: a handle from `curl_mime_init` or null.
    let Some(m) = (unsafe { m.as_mut() }) else {
        return std::ptr::null_mut();
    };
    m.parts.push(Box::new(0));
    let part: &mut u8 = m.parts.last_mut().expect("just pushed");
    (part as *mut u8).cast()
}
/// The part setters: taken, nothing kept (nothing is sent).
pub extern "C" fn curl_mime_name(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_filename(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_type(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_encoder(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_filedata(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_data(_p: Ptr, _data: *const c_char, _size: usize) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_data_cb(_p: Ptr, _size: i64, _read: Ptr, _seek: Ptr, _free: Ptr, _arg: Ptr) -> Code {
    CURLE_OK
}
/// The subpart's MIME belongs to the part from now on, as libcurl has it;
/// it is not freed with it here (a few bytes).
pub extern "C" fn curl_mime_subparts(_p: Ptr, _m: *mut Mime) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_headers(_p: Ptr, _headers: *mut Slist, _take: c_int) -> Code {
    CURLE_OK
}
/// `CURL_FORMADD_DISABLED`: forms are not built.
pub extern "C" fn curl_formadd(_post: *mut Ptr, _last: *mut Ptr, _option: c_int) -> c_int {
    7
}
pub extern "C" fn curl_formget(_form: Ptr, _arg: Ptr, _append: Ptr) -> c_int {
    0
}
pub extern "C" fn curl_formfree(_form: Ptr) {}

// Multi handles.

type MultiCode = c_int;
const CURLM_OK: MultiCode = 0;
const CURLM_BAD_HANDLE: MultiCode = 1;
const CURLM_BAD_EASY_HANDLE: MultiCode = 2;
const CURLM_ADDED_ALREADY: MultiCode = 7;
const CURLMSG_DONE: c_int = 1;

/// `struct CURLMsg`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    msg: c_int,
    easy: *mut Easy,
    result: usize,
}

pub struct Multi {
    /// Added handles; `true` once their transfer has ended.
    handles: Vec<(*mut Easy, bool)>,
    messages: VecDeque<Message>,
    /// The message `curl_multi_info_read` last gave (valid until its next call).
    current: Message,
}

fn multi<'a>(m: *mut Multi) -> Option<&'a mut Multi> {
    // SAFETY: a handle from `curl_multi_init` or null.
    unsafe { m.as_mut() }
}

pub extern "C" fn curl_multi_init() -> *mut Multi {
    Box::into_raw(Box::new(Multi {
        handles: Vec::new(),
        messages: VecDeque::new(),
        current: Message { msg: 0, easy: std::ptr::null_mut(), result: 0 },
    }))
}
pub extern "C" fn curl_multi_cleanup(m: *mut Multi) -> MultiCode {
    if m.is_null() {
        return CURLM_BAD_HANDLE;
    }
    // SAFETY: made by `curl_multi_init`.
    drop(unsafe { Box::from_raw(m) });
    CURLM_OK
}
pub extern "C" fn curl_multi_add_handle(m: *mut Multi, e: *mut Easy) -> MultiCode {
    let Some(m) = multi(m) else {
        return CURLM_BAD_HANDLE;
    };
    if e.is_null() {
        return CURLM_BAD_EASY_HANDLE;
    }
    if m.handles.iter().any(|(h, _)| *h == e) {
        return CURLM_ADDED_ALREADY;
    }
    m.handles.push((e, false));
    CURLM_OK
}
pub extern "C" fn curl_multi_remove_handle(m: *mut Multi, e: *mut Easy) -> MultiCode {
    let Some(m) = multi(m) else {
        return CURLM_BAD_HANDLE;
    };
    m.handles.retain(|(h, _)| *h != e);
    m.messages.retain(|msg| msg.easy != e);
    CURLM_OK
}
/// Every added transfer ends at once, failing to resolve its host: one
/// done message each, nothing left running.
pub extern "C" fn curl_multi_perform(m: *mut Multi, running: *mut c_int) -> MultiCode {
    let Some(m) = multi(m) else {
        return CURLM_BAD_HANDLE;
    };
    for (e, done) in &mut m.handles {
        if !*done {
            *done = true;
            let result = easy(*e).map_or(CURLE_COULDNT_RESOLVE_HOST, |e| fail(e));
            m.messages.push_back(Message { msg: CURLMSG_DONE, easy: *e, result: result as usize });
        }
    }
    if !running.is_null() {
        // SAFETY: the title's out parameter.
        unsafe { running.write(0) };
    }
    CURLM_OK
}
pub extern "C" fn curl_multi_info_read(m: *mut Multi, left: *mut c_int) -> *mut Message {
    let Some(m) = multi(m) else {
        return std::ptr::null_mut();
    };
    let next = m.messages.pop_front();
    if !left.is_null() {
        // SAFETY: the title's out parameter.
        unsafe { left.write(m.messages.len() as c_int) };
    }
    match next {
        Some(msg) => {
            m.current = msg;
            &raw mut m.current
        }
        None => std::ptr::null_mut(),
    }
}
/// Nothing is ever in flight: no descriptor is ready, at once.
pub extern "C" fn curl_multi_wait(m: *mut Multi, _fds: Ptr, _n: c_uint, _timeout_ms: c_int, ready: *mut c_int) -> MultiCode {
    if m.is_null() {
        return CURLM_BAD_HANDLE;
    }
    if !ready.is_null() {
        // SAFETY: the title's out parameter.
        unsafe { ready.write(0) };
    }
    CURLM_OK
}
pub extern "C" fn curl_multi_poll(m: *mut Multi, fds: Ptr, n: c_uint, timeout_ms: c_int, ready: *mut c_int) -> MultiCode {
    curl_multi_wait(m, fds, n, timeout_ms, ready)
}
pub extern "C" fn curl_multi_wakeup(m: *mut Multi) -> MultiCode {
    if m.is_null() { CURLM_BAD_HANDLE } else { CURLM_OK }
}
pub extern "C" fn curl_multi_setopt(m: *mut Multi, _option: c_int, _value: usize) -> MultiCode {
    if m.is_null() { CURLM_BAD_HANDLE } else { CURLM_OK }
}
pub extern "C" fn curl_multi_strerror(code: MultiCode) -> *const c_char {
    match code {
        CURLM_OK => c"No error",
        CURLM_BAD_HANDLE => c"Invalid multi handle",
        CURLM_BAD_EASY_HANDLE => c"Invalid easy handle",
        CURLM_ADDED_ALREADY => c"The easy handle is already added to a multi handle",
        _ => c"Error (XCurl offline)",
    }
    .as_ptr()
}

// Shares: accepted.

pub extern "C" fn curl_share_init() -> *mut u8 {
    Box::into_raw(Box::new(0u8))
}
pub extern "C" fn curl_share_setopt(s: *mut u8, _option: c_int, _value: usize) -> c_int {
    // CURLSHE_OK, CURLSHE_INVALID.
    if s.is_null() { 3 } else { 0 }
}
pub extern "C" fn curl_share_cleanup(s: *mut u8) -> c_int {
    if s.is_null() {
        return 3;
    }
    // SAFETY: made by `curl_share_init`.
    drop(unsafe { Box::from_raw(s) });
    0
}
pub extern "C" fn curl_share_strerror(code: c_int) -> *const c_char {
    if code == 0 { c"No error" } else { c"Invalid share handle" }.as_ptr()
}

// The URL API: a URL kept as its parts.

type UrlCode = c_int;
const CURLUE_OK: UrlCode = 0;
const CURLUE_BAD_HANDLE: UrlCode = 1;
const CURLUE_BAD_PARTPOINTER: UrlCode = 2;
const CURLUE_MALFORMED_INPUT: UrlCode = 3;
const CURLUE_BAD_PORT_NUMBER: UrlCode = 4;
const CURLUE_UNSUPPORTED_SCHEME: UrlCode = 5;
const CURLUE_URLDECODE: UrlCode = 6;
const CURLUE_UNKNOWN_PART: UrlCode = 9;
const CURLUE_NO_SCHEME: UrlCode = 10;
const CURLUE_NO_HOST: UrlCode = 14;
const CURLUE_NO_PORT: UrlCode = 15;

/// `curl_url_set`/`curl_url_get` flags this build honours (curl 7.76
/// `urlapi.h` values).
const CURLU_DEFAULT_PORT: c_uint = 1 << 0;
const CURLU_NO_DEFAULT_PORT: c_uint = 1 << 1;
const CURLU_DEFAULT_SCHEME: c_uint = 1 << 2;
const CURLU_NON_SUPPORT_SCHEME: c_uint = 1 << 3;
const CURLU_PATH_AS_IS: c_uint = 1 << 4;
const CURLU_URLDECODE: c_uint = 1 << 6;
const CURLU_URLENCODE: c_uint = 1 << 7;
const CURLU_APPENDQUERY: c_uint = 1 << 8;
const CURLU_GUESS_SCHEME: c_uint = 1 << 9;
/// The "no such part" code of part `index`: `CURLUE_NO_SCHEME` (10) and on
/// for scheme, user, password, options, host and port, then query and
/// fragment. curl 7.76 has no `CURLUE_NO_ZONEID`; a missing zone id keeps
/// the `ifmissing` default, `CURLUE_UNKNOWN_PART`.
fn no_part(index: usize) -> UrlCode {
    match index {
        1..=5 => 9 + index as UrlCode,
        6 => CURLUE_NO_PORT,
        8 => 16,
        9 => 17,
        _ => CURLUE_UNKNOWN_PART,
    }
}

const URL: c_int = 0;
const SCHEME: c_int = 1;
const PORT: c_int = 6;
const QUERY: c_int = 8;
const PARTS: usize = 11;

/// `Curl_isunreserved`: the bytes `CURLU_URLENCODE` copies through unchanged.
fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// `CURLU_URLENCODE` for one part, as curl 7.76's `curl_url_set` does it:
/// spaces become `+` in a query, `/` survives in a path, and the first `=`
/// survives in an appended query.
fn encode_part(value: &str, plus: bool, skip_slash: bool, skip_first_equals: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(value.len());
    let mut first_equals = skip_first_equals;
    for &b in value.as_bytes() {
        if b == b' ' && plus {
            out.push('+');
        } else if unreserved(b) || (b == b'/' && skip_slash) || (b == b'=' && first_equals) {
            if b == b'=' {
                first_equals = false;
            }
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xf) as usize] as char);
        }
    }
    out
}

/// `CURLU_URLENCODE` for a whole URL's path, as curl 7.76's `strcpy_url`
/// does it: printable bytes pass, a space is `%20` before `?` and `+` after.
fn encode_whole_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(path.len());
    let mut before_query = true;
    for &b in path.as_bytes() {
        match b {
            b'?' => {
                before_query = false;
                out.push('?');
            }
            b' ' if before_query => out.push_str("%20"),
            b' ' => out.push('+'),
            b if b < 0x20 || b == 0x7f || b >= 0x80 => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0xf) as usize] as char);
            }
            b => out.push(b as char),
        }
    }
    out
}

/// The port syntax of curl 7.76's `Curl_parse_port`: decimal only, 1..=65535,
/// with leading zeroes dropped.
fn port_number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = text.parse().ok()?;
    (1..=0xffff).contains(&n).then_some(n)
}

/// A `CURLUPART_PORT` value as curl 7.76 accepts it: `strtol(part, &endp,
/// 10)` for the number (leading whitespace, an optional sign, then decimal
/// digits), `CURLUE_BAD_PORT_NUMBER` for a number outside 1..=65535, and
/// `CURLUE_MALFORMED_INPUT` for anything left after the digits.
fn port_part(text: &str) -> Result<u32, UrlCode> {
    let b = text.as_bytes();
    let mut i = 0;
    // `strtol` skips the C `isspace` set, vertical tab included.
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r') {
        i += 1;
    }
    let negative = match b.get(i) {
        Some(b'+') => {
            i += 1;
            false
        }
        Some(b'-') => {
            i += 1;
            true
        }
        _ => false,
    };
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if start == i {
        // No conversion: `strtol` answers 0, which is out of range.
        return Err(CURLUE_BAD_PORT_NUMBER);
    }
    // A `long` overflow is out of range too, so saturating is enough.
    let n = b[start..i]
        .iter()
        .fold(0u32, |n, &d| n.saturating_mul(10).saturating_add(u32::from(d - b'0')));
    if negative || n == 0 || n > 0xffff {
        return Err(CURLUE_BAD_PORT_NUMBER);
    }
    if i != b.len() {
        return Err(CURLUE_MALFORMED_INPUT);
    }
    Ok(n)
}

/// curl's `MAX_SCHEME_LEN` (urlapi-int.h:26): a scheme is scanned in a
/// `MAX_SCHEME_LEN + 1` buffer, so 40 characters before `:/` make a scheme
/// and 41 do not.
const MAX_SCHEME_LEN: usize = 40;

/// curl 7.76's `Curl_is_absolute_url`: a scheme only at the start, `ALPHA *
/// ( ALPHA / DIGIT / "+" / "-" / "." )`, then `:` and `/`. The scheme is
/// scanned in curl's `MAX_SCHEME_LEN + 1` buffer (`urlapi.c:703`, `:1336`):
/// a prefix of more than 40 characters before `:/` is not a scheme, and the
/// string is then relative. The remainder starts at the colon, so one to
/// three slashes follow it (`http:/h` is a valid absolute URL to curl).
fn absolute_scheme(url: &str) -> Option<(&str, &str)> {
    let b = url.as_bytes();
    if b.is_empty() {
        return None;
    }
    // curl's WIN32 build: `c:...` is a drive path, not a scheme.
    #[cfg(windows)]
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return None;
    }
    let mut i = 0;
    while i <= MAX_SCHEME_LEN && i < b.len() {
        let c = b[i];
        if c == b':' && b.get(i + 1) == Some(&b'/') {
            return Some((&url[..i], &url[i + 1..]));
        }
        if c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.') {
            i += 1;
        } else {
            break;
        }
    }
    None
}

/// The schemes this build implements (the protocol list `VersionInfo`
/// advertises).
fn supported_scheme(scheme: &str) -> bool {
    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
}

/// The default port of a scheme this build knows.
fn default_port(scheme: &str) -> Option<u16> {
    match scheme.to_ascii_lowercase().as_str() {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// curl's `Curl_dedotdotify`: RFC 3986's `remove_dot_segments`, keeping
/// empty segments (`/a//b` stays) and a trailing slash after `.` or `..`.
fn dedotdotify(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut segments = path.split('/');
    if absolute {
        segments.next();
    }
    let mut out: Vec<&str> = Vec::new();
    for segment in segments {
        match segment {
            "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let mut result = String::with_capacity(path.len());
    if absolute {
        result.push('/');
    }
    result.push_str(&out.join("/"));
    let trailing = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    if trailing && !result.ends_with('/') {
        result.push('/');
    }
    result
}

/// The legacy `CURLU_GUESS_SCHEME` table.
fn guess_scheme(host: &str) -> &'static str {
    let host = host.to_ascii_lowercase();
    for (prefix, scheme) in [
        ("ftp.", "ftp"),
        ("dict.", "dict"),
        ("ldap.", "ldap"),
        ("imap.", "imap"),
        ("smtp.", "smtp"),
        ("pop3.", "pop3"),
    ] {
        if host.starts_with(prefix) {
            return scheme;
        }
    }
    "http"
}

#[derive(Clone, Default)]
pub struct Url {
    /// By `CURLUPart` (the whole URL, 0, is made of the others).
    parts: [Option<String>; PARTS],
}

impl Url {
    /// `scheme://[user[:password]@]host[:port][/path][?query][#fragment]`.
    /// A URL without a scheme is accepted when `flags` names one
    /// (`CURLU_DEFAULT_SCHEME`, `CURLU_GUESS_SCHEME`), as curl does. An
    /// explicit scheme is lowercased and must be one curl knows unless
    /// `CURLU_NON_SUPPORT_SCHEME` says otherwise; a guessed one is not
    /// validated (7.76's `seturl`). Dot segments are removed unless
    /// `CURLU_PATH_AS_IS`, and `CURLU_URLENCODE` encodes the whole tail
    /// before it is split into path, query and fragment.
    fn parse(&mut self, url: &str, flags: c_uint) -> UrlCode {
        let explicit = absolute_scheme(url);
        let had_scheme = explicit.is_some();
        let (scheme, rest) = match explicit {
            Some((scheme, rest)) => (Some(scheme), rest),
            None if flags & CURLU_DEFAULT_SCHEME != 0 => (Some("https"), url),
            None if flags & CURLU_GUESS_SCHEME != 0 => (None, url),
            None => return CURLUE_MALFORMED_INPUT,
        };
        // `seturl` takes one to three slashes after an absolute scheme's
        // colon (`http:/h`, `http://h`, `http:///h`).
        let rest = if had_scheme {
            let slashes = rest.bytes().take_while(|&b| b == b'/').count();
            if !(1..=3).contains(&slashes) {
                return CURLUE_MALFORMED_INPUT;
            }
            &rest[slashes..]
        } else {
            rest
        };
        let scheme = scheme.map(|s| s.to_ascii_lowercase());
        if had_scheme
            && flags & CURLU_NON_SUPPORT_SCHEME == 0
            && !scheme.as_deref().is_some_and(supported_scheme)
        {
            return CURLUE_UNSUPPORTED_SCHEME;
        }
        let (rest, fragment) = rest.split_once('#').map_or((rest, None), |(a, b)| (a, Some(b)));
        let (rest, query) = rest.split_once('?').map_or((rest, None), |(a, b)| (a, Some(b)));
        let (authority, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
        let (user_info, host_port) = authority.rsplit_once('@').map_or((None, authority), |(a, b)| (Some(a), b));
        let (user, password) = match user_info {
            Some(u) => u.split_once(':').map_or((Some(u), None), |(a, b)| (Some(a), Some(b))),
            None => (None, None),
        };
        // The port rule of curl 7.76's `Curl_parse_port`: a colon with
        // nothing after it is dropped when the URL had a scheme, a first
        // character that is not a digit is a bad port, and the number is
        // decimal 1..=65535 with leading zeroes removed.
        let (host, port) = if host_port.starts_with('[') {
            let Some(end) = host_port.find(']') else {
                return CURLUE_MALFORMED_INPUT;
            };
            let (host, after) = host_port.split_at(end + 1);
            match after {
                "" => (host, None),
                _ => {
                    let Some(port) = after.strip_prefix(':') else {
                        return CURLUE_MALFORMED_INPUT;
                    };
                    if port.is_empty() {
                        if !had_scheme {
                            return CURLUE_BAD_PORT_NUMBER;
                        }
                        (host, None)
                    } else {
                        match port_number(port) {
                            Some(port) => (host, Some(port.to_string())),
                            None => return CURLUE_BAD_PORT_NUMBER,
                        }
                    }
                }
            }
        } else if let Some((host, port)) = host_port.split_once(':') {
            if port.is_empty() {
                if !had_scheme {
                    return CURLUE_BAD_PORT_NUMBER;
                }
                (host, None)
            } else if !port.as_bytes()[0].is_ascii_digit() {
                return CURLUE_BAD_PORT_NUMBER;
            } else {
                match port_number(port) {
                    Some(port) => (host, Some(port.to_string())),
                    None => return CURLUE_BAD_PORT_NUMBER,
                }
            }
        } else {
            (host_port, None)
        };
        if host.is_empty() {
            return CURLUE_MALFORMED_INPUT;
        }
        let scheme = scheme.unwrap_or_else(|| guess_scheme(host).to_owned());
        // `seturl` URL-encodes the whole unsplit tail first, then splits the
        // fragment and query off it (so a fragment's space is a `+`).
        let (path, query, fragment) = if flags & CURLU_URLENCODE != 0 && !path.is_empty() {
            let mut tail = path.to_owned();
            if let Some(query) = query {
                tail.push('?');
                tail.push_str(query);
            }
            if let Some(fragment) = fragment {
                tail.push('#');
                tail.push_str(fragment);
            }
            let encoded = encode_whole_path(&tail);
            let (rest, fragment) = encoded
                .split_once('#')
                .map_or((encoded.as_str(), None), |(a, b)| (a, Some(b.to_owned())));
            let (path, query) = rest
                .split_once('?')
                .map_or((rest, None), |(a, b)| (a, Some(b.to_owned())));
            (path.to_owned(), query, fragment)
        } else {
            (path.to_owned(), query.map(str::to_owned), fragment.map(str::to_owned))
        };
        let path = if flags & CURLU_PATH_AS_IS != 0 {
            path
        } else {
            dedotdotify(&path)
        };
        let owned = |s: Option<&str>| s.map(str::to_owned);
        self.parts = Default::default();
        self.parts[1] = Some(scheme);
        self.parts[2] = owned(user);
        self.parts[3] = owned(password);
        self.parts[5] = Some(host.to_owned());
        self.parts[6] = port;
        self.parts[7] = Some(path);
        self.parts[8] = query;
        self.parts[9] = fragment;
        CURLUE_OK
    }

    /// The URL the parts make. `CURLU_DEFAULT_SCHEME` supplies `https` when
    /// the handle has no scheme (`CURLUE_NO_SCHEME` otherwise, checked
    /// before the host as 7.76 does), `CURLU_DEFAULT_PORT` adds the
    /// scheme's default port, and `CURLU_NO_DEFAULT_PORT` leaves it out.
    fn whole(&self, flags: c_uint) -> Result<String, UrlCode> {
        let p = &self.parts;
        // 7.76's `geturl` builds a `file:` URL from the path and fragment
        // alone: no host, user, password, port or query. An unset path is
        // the "(nil)" curl's own `aprintf` prints for a NULL string.
        if let Some(scheme) = p[1].as_deref()
            && scheme.eq_ignore_ascii_case("file")
        {
            let mut out = String::from("file://");
            out.push_str(p[7].as_deref().unwrap_or("(nil)"));
            if let Some(fragment) = &p[9] {
                out.push('#');
                out.push_str(fragment);
            }
            return Ok(out);
        }
        // Every other scheme needs the host first: an empty handle answers
        // NO_HOST, and a host with no scheme answers NO_SCHEME.
        let host = p[5].as_deref().ok_or(CURLUE_NO_HOST)?;
        let scheme = match p[1].as_deref() {
            Some(scheme) => scheme,
            None if flags & CURLU_DEFAULT_SCHEME != 0 => "https",
            None => return Err(CURLUE_NO_SCHEME),
        };
        let mut out = format!("{scheme}://");
        // `geturl` prints the user field (empty when unset), then
        // ":password" when a password is set, then '@' when either is.
        if p[2].is_some() || p[3].is_some() {
            out.push_str(p[2].as_deref().unwrap_or(""));
            if let Some(password) = &p[3] {
                out.push(':');
                out.push_str(password);
            }
            out.push('@');
        }
        out.push_str(host);
        let default = default_port(scheme);
        let mut port = p[6].clone();
        if port.is_none() && flags & CURLU_DEFAULT_PORT != 0 {
            port = default.map(|port| port.to_string());
        }
        if flags & CURLU_NO_DEFAULT_PORT != 0
            && port.as_deref().and_then(|text| text.parse::<u16>().ok()) == default
        {
            port = None;
        }
        if let Some(port) = &port {
            out.push(':');
            out.push_str(port);
        }
        // `geturl` inserts a slash when the stored path does not start with
        // one, and an absent path is a lone slash.
        match p[7].as_deref() {
            Some(path) if path.starts_with('/') => out.push_str(path),
            Some(path) => {
                out.push('/');
                out.push_str(path);
            }
            None => out.push('/'),
        }
        // An empty query is stored but left out of the whole URL (7.76).
        if let Some(query) = &p[8]
            && !query.is_empty()
        {
            out.push('?');
            out.push_str(query);
        }
        if let Some(fragment) = &p[9] {
            out.push('#');
            out.push_str(fragment);
        }
        Ok(out)
    }
}

/// curl 7.76's `concat_url`: a relative reference resolved against an
/// absolute base (`https://h/a/b`), for `curl_url_set(CURLUPART_URL)` on a
/// handle that already holds a URL. The pieces it appends are encoded as
/// curl's `strcpy_url` does before merging. `None` when the base has no
/// authority (there is nothing to merge into).
fn concat_url(base: &str, relative: &str) -> Option<String> {
    let host = base.find("//").map_or(0, |i| i + 2);
    // `//host/path` is a host of its own: the base keeps its scheme only.
    if let Some(rest) = relative.strip_prefix("//") {
        let mut out = base.to_owned();
        out.truncate(host);
        out.push_str(&encode_url(rest, false));
        return Some(out);
    }
    if !relative.starts_with('/') {
        // A relative path or query: the base's query goes, and its last
        // path segment too unless the reference is a query.
        let mut out = base.to_owned();
        if let Some(query) = out[host..].find('?') {
            out.truncate(host + query);
        }
        if !relative.starts_with('?')
            && let Some(slash) = out[host..].rfind('/')
        {
            out.truncate(host + slash);
        }
        // `.` and `..` climb the base's path; `..` stops at the host.
        let mut rest = relative.strip_prefix("./").unwrap_or(relative);
        let mut level = 0usize;
        while let Some(stripped) = rest.strip_prefix("../") {
            level += 1;
            rest = stripped;
        }
        for _ in 0..level {
            match out[host..].rfind('/') {
                // Remove the last segment, keeping the slash before it (so
                // climbing past the first one leaves `scheme://host/`).
                Some(slash) if slash > 0 => out.truncate(host + slash + 1),
                _ => {
                    out.truncate(host);
                    out.push('/');
                    break;
                }
            }
        }
        if !(rest.starts_with('/') || rest.starts_with('?') || out.ends_with('/')) {
            out.push('/');
        }
        out.push_str(&encode_url(rest, true));
        return Some(out);
    }
    // An absolute path on the same host: the base keeps scheme and host.
    let mut out = base.to_owned();
    let end = match (out[host..].find('/'), out[host..].find('?')) {
        (Some(slash), Some(query)) if query < slash => host + query,
        (Some(slash), _) => host + slash,
        (None, Some(query)) => host + query,
        (None, None) => out.len(),
    };
    out.truncate(end);
    out.push_str(&encode_url(relative, true));
    Some(out)
}

/// curl 7.76's `find_host_sep`: where the host ends in a URL string (after
/// the first `//`, at the first `/` or `?`, whichever comes first).
fn host_separator(text: &str) -> usize {
    let start = text.find("//").map_or(0, |i| i + 2);
    let query = text[start..].find('?').map_or(text.len(), |i| start + i);
    let slash = text[start..].find('/').map_or(text.len(), |i| start + i);
    slash.min(query)
}

/// curl 7.76's `strcpy_url` for a piece being merged: printable bytes pass,
/// a space is `%20` before `?` and `+` after, and bytes that are not
/// printable are percent-encoded. `relative` writes from the start; a full
/// URL skips its host (to the first `/` or `?`).
fn encode_url(text: &str, relative: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let skip = if relative { 0 } else { host_separator(text) };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..skip]);
    let mut before_query = true;
    for &b in text[skip..].as_bytes() {
        match b {
            b'?' => {
                before_query = false;
                out.push('?');
            }
            b' ' if before_query => out.push_str("%20"),
            b' ' => out.push('+'),
            b if b < 0x20 || b == 0x7f || b >= 0x80 => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0xf) as usize] as char);
            }
            b => out.push(b as char),
        }
    }
    out
}

/// `Curl_urldecode` as `curl_url_get(CURLU_URLDECODE)` uses it: `%XX`
/// decoded, a broken escape or a control byte refused.
fn percent_decode(text: &[u8]) -> Result<Vec<u8>, UrlCode> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'%' {
            let hex = |b: u8| (b as char).to_digit(16).map(|digit| digit as u8);
            if i + 2 < text.len()
                && let (Some(high), Some(low)) = (hex(text[i + 1]), hex(text[i + 2]))
            {
                let byte = high * 16 + low;
                if byte < 0x20 || byte == 0x7f {
                    return Err(CURLUE_URLDECODE);
                }
                out.push(byte);
                i += 3;
                continue;
            }
            return Err(CURLUE_URLDECODE);
        }
        out.push(text[i]);
        i += 1;
    }
    Ok(out)
}

fn url<'a>(u: *mut Url) -> Option<&'a mut Url> {
    // SAFETY: a handle from `curl_url` or null.
    unsafe { u.as_mut() }
}

pub extern "C" fn curl_url() -> *mut Url {
    Box::into_raw(Box::default())
}
pub extern "C" fn curl_url_cleanup(u: *mut Url) {
    if !u.is_null() {
        // SAFETY: made by `curl_url` or `curl_url_dup`.
        drop(unsafe { Box::from_raw(u) });
    }
}
pub extern "C" fn curl_url_dup(u: *mut Url) -> *mut Url {
    url(u).map_or(std::ptr::null_mut(), |u| Box::into_raw(Box::new(u.clone())))
}
/// `curl_url_set(url, part, content, flags)`: a whole URL is split into its
/// parts; null content clears a part. Honours `CURLU_DEFAULT_SCHEME`,
/// `CURLU_GUESS_SCHEME`, `CURLU_URLENCODE` and `CURLU_APPENDQUERY` for the
/// parts curl applies them to, and validates ports as curl does.
pub extern "C" fn curl_url_set(u: *mut Url, what: c_int, content: *const c_char, flags: c_uint) -> UrlCode {
    let Some(u) = url(u) else {
        return CURLUE_BAD_HANDLE;
    };
    let Some(index) = usize::try_from(what).ok().filter(|&i| i < PARTS) else {
        return CURLUE_UNKNOWN_PART;
    };
    let value = text(content).map(|c| c.to_string_lossy().into_owned());
    if what == URL {
        return match value {
            None => {
                *u = Url::default();
                CURLUE_OK
            }
            Some(v) if v.is_empty() => {
                // A blank reference keeps the URL the handle already holds.
                // A deliberate deviation from curl 7.76: its `seturl` routes
                // an empty part through `concat_url` (urlapi.c:1336-1363),
                // whose base truncation (urlapi.c:300-317) and slash append
                // (:409-416) turn a set on `https://h/a/b` into
                // `https://h/a/`. RFC 3986 calls "" the same-document
                // reference, which keeps the URL, and that is the lower-risk
                // reading here. On an empty handle there is nothing to keep
                // and it is parsed alone (and refused).
                match u.whole(CURLU_DEFAULT_SCHEME) {
                    Ok(_) => CURLUE_OK,
                    Err(_) => u.parse(&v, flags),
                }
            }
            Some(v) if absolute_scheme(&v).is_some() => u.parse(&v, flags),
            Some(v) => {
                // A relative reference is resolved against the handle's
                // URL, as curl 7.76's `concat_url` does. An empty handle has
                // nothing to resolve against and is parsed alone.
                match u.whole(flags) {
                    Ok(base) => match concat_url(&base, &v) {
                        Some(joined) => u.parse(&joined, flags),
                        None => CURLUE_MALFORMED_INPUT,
                    },
                    Err(_) => u.parse(&v, flags),
                }
            }
        };
    }
    // A scheme is stored as given (curl does not lowercase a set part). Its
    // length is checked first -- 7.76 answers MALFORMED_INPUT for more than
    // `MAX_SCHEME_LEN` bytes even with `CURLU_NON_SUPPORT_SCHEME` -- and an
    // explicit one must be one curl knows unless the caller says so.
    if index == 1 && let Some(v) = &value {
        if v.len() > MAX_SCHEME_LEN {
            return CURLUE_MALFORMED_INPUT;
        }
        if flags & CURLU_NON_SUPPORT_SCHEME == 0 && !supported_scheme(v) {
            return CURLUE_UNSUPPORTED_SCHEME;
        }
    }
    // A deliberate deviation from both curl baselines: 7.76 stores the port
    // text verbatim (`" 0080"` stays `" 0080"`) and 8.23 rejects anything
    // that is not a canonical number. This build normalises through
    // `port_part` (`" 0080"` is stored as `"80"`); the title supplies
    // well-formed ports, and a canonical store keeps `curl_url_get`
    // round-trips stable. A port is never URL-encoded.
    if index == 6 {
        return match value {
            Some(v) => match port_part(&v) {
                Ok(port) => {
                    u.parts[6] = Some(port.to_string());
                    CURLUE_OK
                }
                Err(code) => code,
            },
            None => {
                u.parts[6] = None;
                CURLUE_OK
            }
        };
    }
    let value = value.map(|v| {
        if flags & CURLU_URLENCODE != 0 && index != 1 {
            encode_part(
                &v,
                index == 8,
                index == 7,
                index == 8 && flags & CURLU_APPENDQUERY != 0,
            )
        } else {
            v
        }
    });
    if index == 8 && flags & CURLU_APPENDQUERY != 0 && let Some(v) = value {
        let query = match u.parts[8].take() {
            Some(old) if !old.is_empty() => {
                // curl only adds '&' when the old query does not end in one.
                let separator = if old.ends_with('&') { "" } else { "&" };
                format!("{old}{separator}{v}")
            }
            _ => v,
        };
        u.parts[8] = Some(query);
        return CURLUE_OK;
    }
    u.parts[index] = value;
    CURLUE_OK
}
/// `curl_url_get(url, part, out, flags)`: a copy the title frees with
/// `curl_free`, or the "no such part" code. `CURLU_URLDECODE` decodes the
/// text parts (a query's `+` becomes a space first; a scheme or port is
/// never decoded), and the whole URL honours `CURLU_DEFAULT_SCHEME`,
/// `CURLU_DEFAULT_PORT` and `CURLU_NO_DEFAULT_PORT`.
pub extern "C" fn curl_url_get(u: *mut Url, what: c_int, out: *mut *mut c_char, flags: c_uint) -> UrlCode {
    let Some(u) = url(u) else {
        return CURLUE_BAD_HANDLE;
    };
    if out.is_null() {
        return CURLUE_BAD_PARTPOINTER;
    }
    // curl 7.76 writes `*out = NULL` once here, after the handle and out
    // pointer checks, so every later failure (an unknown part, a URL that
    // does not build) leaves the title's pointer null.
    // SAFETY: the title's out parameter.
    unsafe { out.write(std::ptr::null_mut()) };
    let Some(index) = usize::try_from(what).ok().filter(|&i| i < PARTS) else {
        return CURLUE_UNKNOWN_PART;
    };
    let value = match what {
        URL => match u.whole(flags) {
            Ok(url) => Some(url),
            Err(code) => return code,
        },
        // A URL always has a path.
        7 => Some(u.parts[7].clone().unwrap_or_else(|| "/".into())),
        // The port part answers the scheme's default when asked, and hides
        // a stored default port when asked.
        PORT => {
            let port = u.parts[6].clone();
            let scheme = u.parts[1].as_deref();
            if port.is_none() && flags & CURLU_DEFAULT_PORT != 0 {
                scheme.and_then(default_port).map(|port| port.to_string())
            } else if let (Some(port), Some(scheme)) = (&port, scheme)
                && flags & CURLU_NO_DEFAULT_PORT != 0
                && port.parse::<u16>().ok() == default_port(scheme)
            {
                None
            } else {
                port
            }
        }
        _ => u.parts[index].clone(),
    };
    match value {
        Some(v) => {
            let bytes = if flags & CURLU_URLDECODE != 0 && !matches!(what, URL | SCHEME | PORT) {
                let text = if what == QUERY {
                    // curl's `plusdecode` runs before the percent decode.
                    v.bytes().map(|b| if b == b'+' { b' ' } else { b }).collect()
                } else {
                    v.into_bytes()
                };
                match percent_decode(&text) {
                    Ok(decoded) => decoded,
                    Err(code) => return code,
                }
            } else {
                v.into_bytes()
            };
            // SAFETY: as above.
            unsafe { out.write(give(&bytes)) };
            CURLUE_OK
        }
        None => no_part(index),
    }
}

// Versions.

pub extern "C" fn curl_version() -> *const c_char {
    c"libcurl/7.76.0 (LVInux, offline)".as_ptr()
}

/// `curl_version_info_data` at `CURLVERSION_NINTH`, 7.76's
/// `CURLVERSION_NOW` (curl.h:2877): the version, no SSL, no zlib, HTTP and
/// HTTPS (the protocols titles ask for), and the SEVENTH..NINTH tail
/// (`cainfo`, `capath`, zstd, `hyper_version`) all empty. A caller indexing
/// by its 7.76 header reads the whole struct, so its size and offsets are
/// pinned by a test below.
#[repr(C)]
pub struct VersionInfo {
    age: c_int,
    version: *const c_char,
    version_num: c_uint,
    host: *const c_char,
    features: c_int,
    ssl_version: *const c_char,
    ssl_version_num: c_long,
    libz_version: *const c_char,
    protocols: *const *const c_char,
    ares: *const c_char,
    ares_num: c_int,
    libidn: *const c_char,
    iconv_ver_num: c_int,
    libssh_version: *const c_char,
    brotli_ver_num: c_uint,
    brotli_version: *const c_char,
    nghttp2_ver_num: c_uint,
    nghttp2_version: *const c_char,
    quic_version: *const c_char,
    // CURLVERSION_SEVENTH.
    cainfo: *const c_char,
    capath: *const c_char,
    // CURLVERSION_EIGHTH.
    zstd_ver_num: c_uint,
    zstd_version: *const c_char,
    // CURLVERSION_NINTH.
    hyper_version: *const c_char,
}

struct Shared<T>(T);
// SAFETY: read-only data of static strings.
unsafe impl<T> Sync for Shared<T> {}
// SAFETY: as above.
unsafe impl<T> Send for Shared<T> {}

pub extern "C" fn curl_version_info(_age: c_int) -> *const VersionInfo {
    static PROTOCOLS: Shared<[*const c_char; 3]> = Shared([c"http".as_ptr(), c"https".as_ptr(), std::ptr::null()]);
    static INFO: OnceLock<Shared<VersionInfo>> = OnceLock::new();
    let null = std::ptr::null();
    let info = INFO.get_or_init(|| {
        Shared(VersionInfo {
            age: 8, // CURLVERSION_NINTH
            version: c"7.76.0".as_ptr(),
            version_num: 0x07_4c_00,
            host: c"x86_64-pc-win32".as_ptr(),
            features: 1 << 0 | 1 << 9, // IPv6, large files
            ssl_version: null,
            ssl_version_num: 0,
            libz_version: null,
            protocols: PROTOCOLS.0.as_ptr(),
            ares: null,
            ares_num: 0,
            libidn: null,
            iconv_ver_num: 0,
            libssh_version: null,
            brotli_ver_num: 0,
            brotli_version: null,
            nghttp2_ver_num: 0,
            nghttp2_version: null,
            quic_version: null,
            cainfo: null,
            capath: null,
            zstd_ver_num: 0,
            zstd_version: null,
            hyper_version: null,
        })
    });
    &info.0
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xcurl",
        dlls: &["xcurl.dll"],
        exports: vec![
            hle_export!(curl_easy_cleanup),
            hle_export!(curl_easy_duphandle),
            hle_export!(curl_easy_escape),
            hle_export!(curl_easy_getinfo),
            hle_export!(curl_easy_init),
            hle_export!(curl_easy_perform),
            hle_export!(curl_easy_reset),
            hle_export!(curl_easy_setopt),
            hle_export!(curl_easy_strerror),
            hle_export!(curl_easy_unescape),
            hle_export!(curl_escape),
            hle_export!(curl_formadd),
            hle_export!(curl_formfree),
            hle_export!(curl_formget),
            hle_export!(curl_free),
            hle_export!(curl_getdate),
            hle_export!(curl_global_cleanup),
            hle_export!(curl_global_init),
            hle_export!(curl_global_init_mem),
            hle_export!(curl_global_sslset),
            hle_export!(curl_mime_addpart),
            hle_export!(curl_mime_data),
            hle_export!(curl_mime_data_cb),
            hle_export!(curl_mime_encoder),
            hle_export!(curl_mime_filedata),
            hle_export!(curl_mime_filename),
            hle_export!(curl_mime_free),
            hle_export!(curl_mime_headers),
            hle_export!(curl_mime_init),
            hle_export!(curl_mime_name),
            hle_export!(curl_mime_subparts),
            hle_export!(curl_mime_type),
            hle_export!(curl_multi_add_handle),
            hle_export!(curl_multi_cleanup),
            hle_export!(curl_multi_info_read),
            hle_export!(curl_multi_init),
            hle_export!(curl_multi_perform),
            hle_export!(curl_multi_poll),
            hle_export!(curl_multi_remove_handle),
            hle_export!(curl_multi_setopt),
            hle_export!(curl_multi_strerror),
            hle_export!(curl_multi_wait),
            hle_export!(curl_multi_wakeup),
            hle_export!(curl_share_cleanup),
            hle_export!(curl_share_init),
            hle_export!(curl_share_setopt),
            hle_export!(curl_share_strerror),
            hle_export!(curl_slist_append),
            hle_export!(curl_slist_free_all),
            hle_export!(curl_unescape),
            hle_export!(curl_url),
            hle_export!(curl_url_cleanup),
            hle_export!(curl_url_dup),
            hle_export!(curl_url_get),
            hle_export!(curl_url_set),
            hle_export!(curl_version),
            hle_export!(curl_version_info),
            hle_export!(xcurl_global_init_mem),
            hle_export!(xcurl_global_resume),
            hle_export!(xcurl_global_set_request_limit),
            hle_export!(xcurl_global_suspend),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(p: *mut c_char) -> String {
        let s = text(p).unwrap().to_string_lossy().into_owned();
        curl_free(p.cast());
        s
    }

    #[test]
    fn every_export_of_the_library_is_served() {
        assert_eq!(module().exports.len(), 61);
    }

    #[test]
    fn transfers_fail_to_resolve_and_say_so() {
        assert_eq!(curl_global_init(3), CURLE_OK);
        let e = curl_easy_init();
        let mut errors = [0u8; CURL_ERROR_SIZE];
        assert_eq!(curl_easy_setopt(e, CURLOPT_ERRORBUFFER, errors.as_mut_ptr() as usize), CURLE_OK);
        assert_eq!(curl_easy_setopt(e, CURLOPT_PRIVATE, 0x77), CURLE_OK);
        assert_eq!(curl_easy_setopt(e, CURLOPT_URL, c"https://example.com/x".as_ptr() as usize), CURLE_OK);
        assert_eq!(curl_easy_setopt(e, 13, 30), CURLE_OK, "a timeout");
        assert_eq!(curl_easy_perform(e), CURLE_COULDNT_RESOLVE_HOST);
        assert!(CStr::from_bytes_until_nul(&errors).unwrap().to_bytes().starts_with(b"Could not resolve host"));
        let (mut private, mut code, mut effective) = (0usize, 9 as c_long, std::ptr::null::<c_char>());
        assert_eq!(curl_easy_getinfo(e, CURLINFO_PRIVATE, (&raw mut private).cast()), CURLE_OK);
        assert_eq!(curl_easy_getinfo(e, CURLINFO_LONG + 2, (&raw mut code).cast()), CURLE_OK);
        assert_eq!(curl_easy_getinfo(e, CURLINFO_EFFECTIVE_URL, (&raw mut effective).cast()), CURLE_OK);
        assert_eq!((private, code), (0x77, 0));
        assert_eq!(text(effective).unwrap().to_bytes(), b"https://example.com/x");
        let copy = curl_easy_duphandle(e);
        assert_eq!(curl_easy_getinfo(copy, CURLINFO_PRIVATE, (&raw mut private).cast()), CURLE_OK);
        assert_eq!(private, 0x77);
        curl_easy_cleanup(copy);
        curl_easy_cleanup(e);
        assert!(!curl_easy_strerror(CURLE_COULDNT_RESOLVE_HOST).is_null());
    }

    #[test]
    fn multi_handles_report_each_transfer_done() {
        let m = curl_multi_init();
        let (a, b) = (curl_easy_init(), curl_easy_init());
        assert_eq!(curl_multi_add_handle(m, a), CURLM_OK);
        assert_eq!(curl_multi_add_handle(m, b), CURLM_OK);
        assert_eq!(curl_multi_add_handle(m, a), CURLM_ADDED_ALREADY);
        let mut running = 9;
        assert_eq!(curl_multi_perform(m, &mut running), CURLM_OK);
        assert_eq!(running, 0);
        let mut left = 9;
        let mut seen = Vec::new();
        loop {
            let msg = curl_multi_info_read(m, &mut left);
            if msg.is_null() {
                break;
            }
            // SAFETY: valid until the next call.
            let msg = unsafe { *msg };
            assert_eq!((msg.msg, msg.result as c_int), (CURLMSG_DONE, CURLE_COULDNT_RESOLVE_HOST));
            seen.push(msg.easy);
        }
        assert_eq!((seen, left), (vec![a, b], 0));
        let mut ready = 9;
        assert_eq!(curl_multi_poll(m, std::ptr::null(), 0, 1000, &mut ready), CURLM_OK);
        assert_eq!(ready, 0);
        assert_eq!(curl_multi_perform(m, &mut running), CURLM_OK, "nothing new");
        assert!(curl_multi_info_read(m, &mut left).is_null());
        assert_eq!(curl_multi_remove_handle(m, a), CURLM_OK);
        assert_eq!(curl_multi_cleanup(m), CURLM_OK);
        curl_easy_cleanup(a);
        curl_easy_cleanup(b);
        assert_eq!(size_of::<Message>(), 24);
    }

    #[test]
    fn lists_escapes_and_urls_work() {
        let list = curl_slist_append(std::ptr::null_mut(), c"Accept: */*".as_ptr());
        let list = curl_slist_append(list, c"X-Two: 2".as_ptr());
        // SAFETY: the list just made.
        unsafe {
            assert_eq!(text((*list).data).unwrap().to_bytes(), b"Accept: */*");
            assert_eq!(text((*(*list).next).data).unwrap().to_bytes(), b"X-Two: 2");
        }
        curl_slist_free_all(list);

        assert_eq!(taken(curl_easy_escape(std::ptr::null_mut(), c"a b/é".as_ptr(), 0)), "a%20b%2F%C3%A9");
        let mut n = 0;
        assert_eq!(taken(curl_easy_unescape(std::ptr::null_mut(), c"a%20b%2f".as_ptr(), 0, &mut n)), "a b/");
        assert_eq!(n, 4);

        let u = curl_url();
        let input = c"https://user:pw@example.com:8443/a/b?q=1#top";
        assert_eq!(curl_url_set(u, URL, input.as_ptr(), 0), CURLUE_OK);
        let get = |what| {
            let mut out = std::ptr::null_mut();
            (curl_url_get(u, what, &mut out, 0), (!out.is_null()).then(|| taken(out)))
        };
        assert_eq!(get(5), (CURLUE_OK, Some("example.com".into())));
        assert_eq!(get(6), (CURLUE_OK, Some("8443".into())));
        assert_eq!(get(8), (CURLUE_OK, Some("q=1".into())));
        assert_eq!(get(URL), (CURLUE_OK, Some(input.to_str().unwrap().into())));
        assert_eq!(curl_url_set(u, 6, std::ptr::null(), 0), CURLUE_OK);
        assert_eq!(get(6), (15, None), "CURLUE_NO_PORT");
        // A scheme-less string is only refused on a handle with nothing to
        // resolve it against; this one holds a URL, so it would be a
        // relative reference. The empty handle is the malformed case.
        let fresh = curl_url();
        assert_eq!(curl_url_set(fresh, URL, c"not a url".as_ptr(), 0), CURLUE_MALFORMED_INPUT);
        curl_url_cleanup(fresh);
        assert_eq!(get(42).0, CURLUE_UNKNOWN_PART);
        curl_url_cleanup(u);

        // SAFETY: a static.
        let info = unsafe { &*curl_version_info(5) };
        assert_eq!(text(info.version).unwrap().to_bytes(), b"7.76.0");
        // SAFETY: the protocol list is NULL-terminated.
        assert_eq!(text(unsafe { *info.protocols }).unwrap().to_bytes(), b"http");
    }

    #[test]
    fn url_flags_and_ports_follow_curl() {
        let u = curl_url();
        let get = |what| {
            let mut out = std::ptr::null_mut();
            (curl_url_get(u, what, &mut out, 0), (!out.is_null()).then(|| taken(out)))
        };
        // No scheme: only accepted with a flag that names one (curl 7.76).
        assert_eq!(curl_url_set(u, URL, c"example.com/x".as_ptr(), 0), CURLUE_MALFORMED_INPUT);
        assert_eq!(
            curl_url_set(u, URL, c"example.com/x".as_ptr(), CURLU_DEFAULT_SCHEME),
            CURLUE_OK
        );
        assert_eq!(get(1), (CURLUE_OK, Some("https".into())));
        assert_eq!(get(URL), (CURLUE_OK, Some("https://example.com/x".into())));
        // A guess is made on a scheme-less URL of its own; on a populated
        // handle a scheme-less string is a relative reference and takes the
        // old URL's host, so each guess gets a fresh handle.
        let guessed = curl_url();
        let guess = |what| {
            let mut out = std::ptr::null_mut();
            (curl_url_get(guessed, what, &mut out, 0), (!out.is_null()).then(|| taken(out)))
        };
        assert_eq!(
            curl_url_set(guessed, URL, c"ftp.example.com/x".as_ptr(), CURLU_GUESS_SCHEME),
            CURLUE_OK
        );
        assert_eq!(guess(1), (CURLUE_OK, Some("ftp".into())));
        curl_url_cleanup(guessed);
        let guessed = curl_url();
        assert_eq!(
            curl_url_set(guessed, URL, c"example.com/x".as_ptr(), CURLU_GUESS_SCHEME),
            CURLUE_OK
        );
        let mut out = std::ptr::null_mut();
        assert_eq!(curl_url_get(guessed, 1, &mut out, 0), CURLUE_OK);
        assert_eq!(taken(out), "http");
        curl_url_cleanup(guessed);
        // Ports: decimal, 1..=65535, leading zeroes dropped.
        for bad in [c"http://host:0/x", c"http://host:99999/x", c"http://host:abc/x"] {
            assert_eq!(curl_url_set(u, URL, bad.as_ptr(), 0), CURLUE_BAD_PORT_NUMBER);
        }
        assert_eq!(curl_url_set(u, URL, c"http://host:0080/x".as_ptr(), 0), CURLUE_OK);
        assert_eq!(get(6), (CURLUE_OK, Some("80".into())));
        assert_eq!(curl_url_set(u, 6, c"70000".as_ptr(), 0), CURLUE_BAD_PORT_NUMBER);
        assert_eq!(curl_url_set(u, 6, c"80x".as_ptr(), 0), CURLUE_MALFORMED_INPUT);
        assert_eq!(curl_url_set(u, 6, c"8080".as_ptr(), 0), CURLUE_OK);
        assert_eq!(get(6), (CURLUE_OK, Some("8080".into())));
        // URLENCODE: query spaces are '+', '=' is encoded unless appended.
        assert_eq!(curl_url_set(u, 8, c"a b=c".as_ptr(), CURLU_URLENCODE), CURLUE_OK);
        assert_eq!(get(8), (CURLUE_OK, Some("a+b%3dc".into())));
        assert_eq!(
            curl_url_set(u, 8, c"d=e".as_ptr(), CURLU_URLENCODE | CURLU_APPENDQUERY),
            CURLUE_OK
        );
        assert_eq!(get(8), (CURLUE_OK, Some("a+b%3dc&d=e".into())));
        // A path keeps its slashes.
        assert_eq!(curl_url_set(u, 7, c"/a b/c".as_ptr(), CURLU_URLENCODE), CURLUE_OK);
        assert_eq!(get(7), (CURLUE_OK, Some("/a%20b/c".into())));
        curl_url_cleanup(u);
    }

    /// The scheme is only a scheme at the start, followed by `:` and one to
    /// three slashes: `://` inside a path or a query does not make one. The
    /// whole tail is encoded before the query and fragment are split from it.
    #[test]
    fn a_scheme_is_only_a_scheme_at_the_start() {
        let url = |u: *mut Url| {
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(u, URL, &mut out, 0), CURLUE_OK);
            taken(out)
        };
        let u = curl_url();
        assert_eq!(curl_url_set(u, URL, c"http:/h".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "http://h/");
        assert_eq!(curl_url_set(u, URL, c"http:///h".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "http://h/");
        assert_eq!(curl_url_set(u, URL, c"http://h/a".as_ptr(), 0), CURLUE_OK);
        assert_eq!(curl_url_set(u, URL, c"http://h/a?next=http://x".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "http://h/a?next=http://x");
        curl_url_cleanup(u);
        // A scheme-less URL with a query that looks absolute is guessed, not
        // split at its `://`.
        let g = curl_url();
        assert_eq!(
            curl_url_set(g, URL, c"example.com/p?next=http://x".as_ptr(), CURLU_GUESS_SCHEME),
            CURLUE_OK
        );
        assert_eq!(url(g), "http://example.com/p?next=http://x");
        curl_url_cleanup(g);
        // The whole tail is encoded before `?` and `#` split it (7.76).
        let e = curl_url();
        assert_eq!(
            curl_url_set(e, URL, c"http://h/p?a b#c d".as_ptr(), CURLU_URLENCODE),
            CURLUE_OK
        );
        let part = |what| {
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(e, what, &mut out, 0), CURLUE_OK);
            taken(out)
        };
        assert_eq!(part(7), "/p");
        assert_eq!(part(8), "a+b");
        assert_eq!(part(9), "c+d");
        assert_eq!(part(URL), "http://h/p?a+b#c+d");
        curl_url_cleanup(e);
    }

    /// curl scans a scheme in a `MAX_SCHEME_LEN + 1` buffer
    /// (urlapi-int.h:26): 40 characters before `:/` is a scheme, 41 is not
    /// and the string is a relative reference.
    #[test]
    fn a_scheme_stops_at_forty_characters() {
        let forty = "a".repeat(MAX_SCHEME_LEN);
        let url = format!("{forty}:/h");
        assert_eq!(absolute_scheme(&url), Some((forty.as_str(), "/h")));
        let forty_one = "a".repeat(MAX_SCHEME_LEN + 1);
        let url = format!("{forty_one}:/h");
        assert_eq!(absolute_scheme(&url), None, "41 characters is no scheme");
        // Through the URL part: 41 characters is resolved against the
        // handle, not stored as a scheme.
        let u = curl_url();
        assert_eq!(curl_url_set(u, URL, c"https://h/a/b".as_ptr(), 0), CURLUE_OK);
        let relative = std::ffi::CString::new(format!("{forty_one}:/h")).unwrap();
        assert_eq!(curl_url_set(u, URL, relative.as_ptr(), 0), CURLUE_OK);
        let mut out = std::ptr::null_mut();
        assert_eq!(curl_url_get(u, URL, &mut out, 0), CURLUE_OK);
        let joined = taken(out);
        curl_url_cleanup(u);
        assert!(joined.starts_with("https://h/a/"), "{joined}");
    }

    /// A scheme-less URL set on a handle that holds one is a relative
    /// reference, resolved as curl 7.76's `concat_url` does.
    #[test]
    fn a_relative_url_is_resolved_against_the_handle() {
        let resolve = |relative: &str| {
            let u = curl_url();
            assert_eq!(curl_url_set(u, URL, c"https://h/a/b".as_ptr(), 0), CURLUE_OK);
            let relative = std::ffi::CString::new(relative).unwrap();
            assert_eq!(curl_url_set(u, URL, relative.as_ptr(), 0), CURLUE_OK);
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(u, URL, &mut out, 0), CURLUE_OK);
            let url = taken(out);
            curl_url_cleanup(u);
            url
        };
        for (relative, want) in [
            ("../c", "https://h/c"),
            ("", "https://h/a/b"),
            ("?q=1", "https://h/a/b?q=1"),
            ("//x/y", "https://x/y"),
            ("/z", "https://h/z"),
            ("./d", "https://h/a/d"),
            ("c", "https://h/a/c"),
        ] {
            assert_eq!(resolve(relative), want, "{relative:?}");
        }
        // On an empty handle there is nothing to resolve against.
        let u = curl_url();
        assert_eq!(curl_url_set(u, URL, c"../c".as_ptr(), 0), CURLUE_MALFORMED_INPUT);
        curl_url_cleanup(u);
    }

    /// `curl_url_get`'s flags and missing-part codes, as 7.76 numbers them.
    #[test]
    fn url_get_flags_and_missing_parts_follow_curl() {
        let u = curl_url();
        let get = |what, flags| {
            let mut out = std::ptr::null_mut();
            let code = curl_url_get(u, what, &mut out, flags);
            (code, (!out.is_null()).then(|| taken(out)))
        };
        assert_eq!(get(URL, 0).0, CURLUE_NO_HOST, "an empty handle");
        assert_eq!(get(SCHEME, 0).0, CURLUE_NO_SCHEME);
        assert_eq!(curl_url_set(u, 5, c"h".as_ptr(), 0), CURLUE_OK);
        assert_eq!(get(URL, 0).0, CURLUE_NO_SCHEME, "a host without a scheme");
        assert_eq!(get(URL, CURLU_DEFAULT_SCHEME).1, Some("https://h/".into()));
        assert_eq!(curl_url_set(u, SCHEME, c"http".as_ptr(), 0), CURLUE_OK);
        assert_eq!(get(URL, 0).1, Some("http://h/".into()));
        assert_eq!(get(PORT, CURLU_DEFAULT_PORT).1, Some("80".into()));
        assert_eq!(curl_url_set(u, PORT, c"80".as_ptr(), 0), CURLUE_OK);
        assert_eq!(get(PORT, CURLU_NO_DEFAULT_PORT), (CURLUE_NO_PORT, None));
        assert_eq!(curl_url_set(u, QUERY, c"a+b%21".as_ptr(), 0), CURLUE_OK);
        assert_eq!(get(QUERY, CURLU_URLDECODE).1, Some("a b!".into()));
        assert_eq!(get(QUERY, 0).1, Some("a+b%21".into()));
        // 7.76 has no CURLUE_NO_ZONEID: the zone id answers UNKNOWN_PART.
        assert_eq!(get(10, 0).0, CURLUE_UNKNOWN_PART);
        // A scheme part must be one this build implements.
        assert_eq!(curl_url_set(u, SCHEME, c"ftp".as_ptr(), 0), CURLUE_UNSUPPORTED_SCHEME);
        assert_eq!(
            curl_url_set(u, SCHEME, c"ftp".as_ptr(), CURLU_NON_SUPPORT_SCHEME),
            CURLUE_OK
        );
        curl_url_cleanup(u);
    }

    /// Parsing lowercases an explicit scheme, removes dot segments (unless
    /// `CURLU_PATH_AS_IS`) and refuses a scheme this build does not have
    /// (unless `CURLU_NON_SUPPORT_SCHEME`); a guessed scheme is not refused.
    #[test]
    fn parsing_normalizes_and_validates_the_scheme() {
        let url = |u: *mut Url, what, flags| {
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(u, what, &mut out, flags), CURLUE_OK);
            taken(out)
        };
        let u = curl_url();
        assert_eq!(curl_url_set(u, URL, c"HTTP://H/a/../b".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u, 1, 0), "http");
        assert_eq!(url(u, URL, 0), "http://H/b");
        assert_eq!(url(u, 7, 0), "/b");
        assert_eq!(curl_url_set(u, URL, c"ftp://h/x".as_ptr(), 0), CURLUE_UNSUPPORTED_SCHEME);
        assert_eq!(
            curl_url_set(u, URL, c"ftp://h/x".as_ptr(), CURLU_NON_SUPPORT_SCHEME),
            CURLUE_OK
        );
        assert_eq!(url(u, 1, 0), "ftp");
        // A guessed scheme is not validated.
        let g = curl_url();
        assert_eq!(
            curl_url_set(g, URL, c"ftp.example.com/x".as_ptr(), CURLU_GUESS_SCHEME),
            CURLUE_OK
        );
        assert_eq!(url(g, 1, 0), "ftp");
        curl_url_cleanup(g);
        // `CURLU_PATH_AS_IS` keeps the dot segments.
        assert_eq!(
            curl_url_set(u, URL, c"http://h/a/../b".as_ptr(), CURLU_PATH_AS_IS),
            CURLUE_OK
        );
        assert_eq!(url(u, 7, 0), "/a/../b");
        // Dot-segment removal keeps empty segments, as curl does.
        assert_eq!(curl_url_set(u, URL, c"http://h/a//b/./c".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u, URL, 0), "http://h/a//b/c");
        curl_url_cleanup(u);
    }

    /// `curl_url_set`'s `CURLUPART_SCHEME` case checks the length before the
    /// protocol list: 41 bytes are `CURLUE_MALFORMED_INPUT` with or without
    /// `CURLU_NON_SUPPORT_SCHEME`, and the stored scheme is left alone.
    #[test]
    fn a_set_scheme_stops_at_forty_characters() {
        let u = curl_url();
        assert_eq!(curl_url_set(u, SCHEME, c"http".as_ptr(), 0), CURLUE_OK);
        let forty_one = std::ffi::CString::new("a".repeat(MAX_SCHEME_LEN + 1)).unwrap();
        assert_eq!(
            curl_url_set(u, SCHEME, forty_one.as_ptr(), 0),
            CURLUE_MALFORMED_INPUT
        );
        assert_eq!(
            curl_url_set(u, SCHEME, forty_one.as_ptr(), CURLU_NON_SUPPORT_SCHEME),
            CURLUE_MALFORMED_INPUT
        );
        let stored = |what| {
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(u, what, &mut out, 0), CURLUE_OK);
            taken(out)
        };
        assert_eq!(stored(SCHEME), "http", "the failed set changes nothing");
        let forty = std::ffi::CString::new("a".repeat(MAX_SCHEME_LEN)).unwrap();
        assert_eq!(
            curl_url_set(u, SCHEME, forty.as_ptr(), CURLU_NON_SUPPORT_SCHEME),
            CURLUE_OK
        );
        assert_eq!(stored(SCHEME), "a".repeat(MAX_SCHEME_LEN));
        curl_url_cleanup(u);
    }

    /// `geturl` builds a `file:` URL from its path and fragment alone, so it
    /// needs no host and ignores user, password, port (and the query); the
    /// prefix is lowercase even when the stored scheme is not.
    #[test]
    fn a_file_url_ignores_host_user_and_port() {
        const USER: c_int = 2;
        const PASSWORD: c_int = 3;
        const HOST: c_int = 5;
        const PATH: c_int = 7;
        const QUERY: c_int = 8;
        const FRAGMENT: c_int = 9;
        let url = |u: *mut Url| {
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(u, URL, &mut out, 0), CURLUE_OK);
            taken(out)
        };
        let u = curl_url();
        assert_eq!(
            curl_url_set(u, SCHEME, c"file".as_ptr(), CURLU_NON_SUPPORT_SCHEME),
            CURLUE_OK
        );
        assert_eq!(curl_url_set(u, PATH, c"/x".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "file:///x", "no host is needed");
        assert_eq!(curl_url_set(u, HOST, c"h".as_ptr(), 0), CURLUE_OK);
        assert_eq!(curl_url_set(u, USER, c"u".as_ptr(), 0), CURLUE_OK);
        assert_eq!(curl_url_set(u, PASSWORD, c"pw".as_ptr(), 0), CURLUE_OK);
        assert_eq!(curl_url_set(u, PORT, c"99".as_ptr(), 0), CURLUE_OK);
        assert_eq!(curl_url_set(u, QUERY, c"q=1".as_ptr(), 0), CURLUE_OK);
        assert_eq!(
            url(u),
            "file:///x",
            "host, user, password, port and query are ignored"
        );
        assert_eq!(curl_url_set(u, FRAGMENT, c"top".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "file:///x#top");
        assert_eq!(
            curl_url_set(u, SCHEME, c"FILE".as_ptr(), CURLU_NON_SUPPORT_SCHEME),
            CURLUE_OK
        );
        assert_eq!(url(u), "file:///x#top", "the file: prefix is lowercase");
        curl_url_cleanup(u);
    }

    /// `geturl` puts a slash before a stored path that does not start with
    /// one; an empty path is that slash by itself.
    #[test]
    fn a_path_without_a_leading_slash_gets_one() {
        const PATH: c_int = 7;
        let url = |u: *mut Url| {
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(u, URL, &mut out, 0), CURLUE_OK);
            taken(out)
        };
        let u = curl_url();
        assert_eq!(curl_url_set(u, URL, c"https://h".as_ptr(), 0), CURLUE_OK);
        assert_eq!(curl_url_set(u, PATH, c"x".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "https://h/x");
        assert_eq!(curl_url_set(u, PATH, c"x/y".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "https://h/x/y");
        assert_eq!(curl_url_set(u, PATH, c"/x".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "https://h/x", "a leading slash is not doubled");
        assert_eq!(curl_url_set(u, PATH, c"".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "https://h/", "an empty path is a lone slash");
        curl_url_cleanup(u);
    }

    /// `CURLUPART_PORT` goes through `strtol`, so leading whitespace and a
    /// sign are accepted, the range check comes before the trailing-junk
    /// check, and a bad number is `BAD_PORT_NUMBER`, not `MALFORMED_INPUT`.
    /// An accepted port is stored canonically (`" 0080"` becomes `"80"`): a
    /// deliberate, documented deviation from curl 7.76, which stores the
    /// text verbatim, and from 8.23, which rejects the set outright. The
    /// title supplies well-formed ports, and canonical text keeps
    /// round-trips stable (see `curl_url_set`'s port branch).
    #[test]
    fn a_set_port_is_strtol() {
        let u = curl_url();
        let set = |text: &str| {
            let text = std::ffi::CString::new(text).unwrap();
            curl_url_set(u, PORT, text.as_ptr(), 0)
        };
        let port = || {
            let mut out = std::ptr::null_mut();
            let code = curl_url_get(u, PORT, &mut out, 0);
            (code, (!out.is_null()).then(|| taken(out)))
        };
        for (text, want) in [
            ("80", "80"),
            (" 80", "80"),
            ("\t80", "80"),
            ("\x0b80", "80"),
            ("+80", "80"),
            ("00080", "80"),
            ("65535", "65535"),
        ] {
            assert_eq!(set(text), CURLUE_OK, "{text:?}");
            assert_eq!(port(), (CURLUE_OK, Some(want.to_owned())), "{text:?}");
        }
        for (text, want) in [
            ("", CURLUE_BAD_PORT_NUMBER),
            (" ", CURLUE_BAD_PORT_NUMBER),
            ("0", CURLUE_BAD_PORT_NUMBER),
            ("+", CURLUE_BAD_PORT_NUMBER),
            ("-80", CURLUE_BAD_PORT_NUMBER),
            ("0x10", CURLUE_BAD_PORT_NUMBER),
            ("70000", CURLUE_BAD_PORT_NUMBER),
            ("70000x", CURLUE_BAD_PORT_NUMBER),
            ("999999999999999999999", CURLUE_BAD_PORT_NUMBER),
            ("80x", CURLUE_MALFORMED_INPUT),
            ("80 ", CURLUE_MALFORMED_INPUT),
            ("80.5", CURLUE_MALFORMED_INPUT),
        ] {
            assert_eq!(set(text), want, "{text:?}");
        }
        // A refused port leaves the stored one alone.
        assert_eq!(port(), (CURLUE_OK, Some("65535".to_owned())));
        curl_url_cleanup(u);
    }

    /// `geturl` prints a password even when the user field is unset:
    /// `:pw@host`, as curl's format string does.
    #[test]
    fn a_password_without_a_user_is_printed() {
        const USER: c_int = 2;
        const PASSWORD: c_int = 3;
        let url = |u: *mut Url| {
            let mut out = std::ptr::null_mut();
            assert_eq!(curl_url_get(u, URL, &mut out, 0), CURLUE_OK);
            taken(out)
        };
        let u = curl_url();
        assert_eq!(curl_url_set(u, URL, c"https://h/".as_ptr(), 0), CURLUE_OK);
        assert_eq!(curl_url_set(u, PASSWORD, c"pw".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "https://:pw@h/");
        assert_eq!(curl_url_set(u, USER, c"u".as_ptr(), 0), CURLUE_OK);
        assert_eq!(url(u), "https://u:pw@h/");
        curl_url_cleanup(u);
    }

    /// The offline debug line names the scheme and host only: a title's URL
    /// can carry a user, a password, a path, a query and a fragment, and
    /// none of them may reach the log. A URL that does not parse is logged
    /// as `unparseable`.
    #[test]
    fn a_logged_url_keeps_only_scheme_and_host() {
        let logged = log_url(Some(c"https://user:secret@host:443/p?token=abc#f"));
        assert_eq!(logged, "https://host");
        for secret in ["user", "secret", "token", "abc"] {
            assert!(!logged.contains(secret), "{secret} leaked into {logged}");
        }
        assert_eq!(log_url(Some(c"not a url")), "unparseable");
        assert_eq!(log_url(None), "unparseable");
    }

    /// `curl_url_get` writes `*out = NULL` once, after the handle and out
    /// pointer checks, as curl 7.76 does, so a failure never leaves the
    /// title's stale value behind. The handle check comes first: a null
    /// handle has no out parameter to write.
    #[test]
    fn a_failed_get_clears_the_out_pointer() {
        let u = curl_url();
        let mut out = 0x1234usize as *mut c_char;
        assert_eq!(curl_url_get(u, URL, &mut out, 0), CURLUE_NO_HOST);
        assert!(out.is_null(), "an empty handle's URL nulls *out");

        let mut out = 0x1234usize as *mut c_char;
        assert_eq!(curl_url_get(u, 99, &mut out, 0), CURLUE_UNKNOWN_PART);
        assert!(out.is_null(), "an unknown part nulls *out");
        curl_url_cleanup(u);

        let mut out = 0x1234usize as *mut c_char;
        assert_eq!(
            curl_url_get(std::ptr::null_mut(), URL, &mut out, 0),
            CURLUE_BAD_HANDLE
        );
        assert_eq!(out as usize, 0x1234, "the handle check writes nothing");
    }

    /// The 7.76 header (`curl.h:2877`, `:2907-2931`) has
    /// `CURLVERSION_NOW = CURLVERSION_NINTH` (8), and its struct continues
    /// past `quic_version` with `cainfo`, `capath`, `zstd_ver_num`,
    /// `zstd_version` and `hyper_version`. A caller indexing by that header
    /// reads the whole allocation, so the x86-64 layout is pinned here.
    #[test]
    fn version_info_matches_the_7_76_ninth_layout() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<VersionInfo>(), 192);
        assert_eq!(offset_of!(VersionInfo, age), 0);
        assert_eq!(offset_of!(VersionInfo, version), 8);
        assert_eq!(offset_of!(VersionInfo, version_num), 16);
        assert_eq!(offset_of!(VersionInfo, host), 24);
        assert_eq!(offset_of!(VersionInfo, features), 32);
        assert_eq!(offset_of!(VersionInfo, ssl_version), 40);
        assert_eq!(offset_of!(VersionInfo, ssl_version_num), 48);
        assert_eq!(offset_of!(VersionInfo, libz_version), 56);
        assert_eq!(offset_of!(VersionInfo, protocols), 64);
        assert_eq!(offset_of!(VersionInfo, ares), 72);
        assert_eq!(offset_of!(VersionInfo, ares_num), 80);
        assert_eq!(offset_of!(VersionInfo, libidn), 88);
        assert_eq!(offset_of!(VersionInfo, iconv_ver_num), 96);
        assert_eq!(offset_of!(VersionInfo, libssh_version), 104);
        assert_eq!(offset_of!(VersionInfo, brotli_ver_num), 112);
        assert_eq!(offset_of!(VersionInfo, brotli_version), 120);
        assert_eq!(offset_of!(VersionInfo, nghttp2_ver_num), 128);
        assert_eq!(offset_of!(VersionInfo, nghttp2_version), 136);
        assert_eq!(offset_of!(VersionInfo, quic_version), 144);
        assert_eq!(offset_of!(VersionInfo, cainfo), 152);
        assert_eq!(offset_of!(VersionInfo, capath), 160);
        assert_eq!(offset_of!(VersionInfo, zstd_ver_num), 168);
        assert_eq!(offset_of!(VersionInfo, zstd_version), 176);
        assert_eq!(offset_of!(VersionInfo, hyper_version), 184);
        let info = curl_version_info(0);
        // SAFETY: `curl_version_info` answers a process-lifetime static.
        unsafe {
            assert_eq!((*info).age, 8, "CURLVERSION_NINTH");
            assert!((*info).cainfo.is_null());
            assert!((*info).capath.is_null());
            assert_eq!((*info).zstd_ver_num, 0);
            assert!((*info).zstd_version.is_null());
            assert!((*info).hyper_version.is_null());
        }
    }
}
