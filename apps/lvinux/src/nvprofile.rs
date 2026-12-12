//! `lvinux nv-profile`: NVIDIA's shader heap for the game, through the driver's own profiles.
//!
//! Ported from Darner's `nvprofile.rs` (GPL-3.0-or-later), which the forks
//! carry: MiniXS `apps/larp/src/nvprofile.rs`, victory-bogdy
//! `apps/bogdy/src/nvprofile.rs` (branch `origin/engine/v1`) and
//! larp-city-github `apps/larp/src/nvprofile.rs`. The driver keeps the
//! compiled code of every pipeline in a heap of 512 MiB by default; a
//! ray-traced session creates more pipelines than that, the heap is
//! exhausted, and the device is lost with `0x887A0005` (`-2005270523`).
//! The profile this command writes sets the driver's own DWORD setting
//! `0x001ABC0F` to the heap size in bytes — 1024 MiB is `0x40000000`,
//! 2048 MiB `0x80000000` (`python3 -c 'print(hex(1024<<20), hex(2048<<20))'`
//! gives both, 2026-12-11). NVIDIA Profile Inspector exposes the same
//! setting; this saves finding it by hand.
//!
//! The driver is reached through `nvapi64.dll` loaded at run time
//! (`nvapi_QueryInterface`, then the `NvAPI_DRS_*` functions); no import
//! library or crate is added, and nothing is downloaded. Every call that
//! touches the driver is `cfg(windows)`; tests exercise the pure pieces only
//! and never load NVAPI.

#[cfg(not(windows))]
use anyhow::{Result, bail};
use clap::ValueEnum;

/// The driver setting: the size of the shader heap, in bytes (a DWORD).
pub const SHADER_HEAP_SETTING: u32 = 0x001A_BC0F;
/// Our profile's name, one per fork ("LVInux (shader heap)").
pub const PROFILE: &str = "LVInux (shader heap)";
/// The driver's own shader heap when no profile sets one.
pub const DEFAULT_HEAP_MIB: u32 = 512;

/// `--heap`: the shader heap this fork asks the driver for, in MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum HeapSize {
    #[value(name = "1024")]
    Mib1024,
    #[value(name = "2048")]
    Mib2048,
}

impl HeapSize {
    pub const fn mib(self) -> u32 {
        match self {
            Self::Mib1024 => 1024,
            Self::Mib2048 => 2048,
        }
    }

    /// The value of the driver's DWORD setting: bytes, not MiB.
    pub const fn bytes(self) -> u32 {
        bytes_of(self.mib())
    }
}

/// MiB to the driver's setting value (bytes), as every fork writes it.
pub const fn bytes_of(mib: u32) -> u32 {
    mib << 20
}

/// What `--check` read from the driver: our profile, and the profile the
/// executable is registered in.
#[derive(Debug, PartialEq, Eq)]
pub struct Status {
    /// The executable name the lookup used (a basename, as `install` writes it).
    pub exe: String,
    /// The setting in "LVInux (shader heap)": `None` when the profile does not
    /// exist, `Some(None)` when it exists without the setting.
    pub ours: Option<Option<u32>>,
    /// The profile the executable is in and that profile's heap setting.
    pub application: Option<(String, Option<u32>)>,
}

impl Status {
    /// The heap that applies to the executable, in bytes: its profile's
    /// setting, or `None` for the driver's 512 MiB default.
    pub fn effective(&self) -> Option<u32> {
        self.application.as_ref().and_then(|(_, heap)| *heap)
    }
}

/// The driver's value shown the way a user reads it. Whole MiB stay exact; a
/// fractional heap is shown to two decimals rather than truncated (the forks'
/// later fix), so a driver value one byte off a round MiB is not understated.
fn describe(value: Option<u32>) -> String {
    match value {
        Some(bytes) if bytes.is_multiple_of(1 << 20) => {
            format!("{} MiB (0x{bytes:08X})", bytes >> 20)
        }
        Some(bytes) => {
            let mib = bytes as f64 / (1u64 << 20) as f64;
            let text = format!("{mib:.2}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned();
            format!("{text} MiB (0x{bytes:08X})")
        }
        None => format!("not set (the driver's {DEFAULT_HEAP_MIB} MiB)"),
    }
}

/// The lines `lvinux nv-profile --check` prints for `status`, in order: the
/// profile this fork owns, the profile the executable is in, and the heap
/// that therefore applies, against the driver's default.
pub fn check_lines(status: &Status) -> Vec<String> {
    let ours = match status.ours {
        None => format!("profile \"{PROFILE}\": absent (nothing of this fork is set)"),
        Some(heap) => format!("profile \"{PROFILE}\": shader heap {}", describe(heap)),
    };
    let application = match &status.application {
        Some((name, heap)) => format!(
            "{}: in profile \"{name}\", shader heap {}",
            status.exe,
            describe(*heap)
        ),
        None => format!("{}: in no profile", status.exe),
    };
    let effective = match status.effective() {
        Some(bytes) => format!(
            "effective shader heap: {}; the driver's default is {DEFAULT_HEAP_MIB} MiB",
            describe(Some(bytes))
        ),
        None => format!(
            "effective shader heap: the driver's {DEFAULT_HEAP_MIB} MiB; \
             `lvinux nv-profile --heap 2048` (as administrator) raises it"
        ),
    };
    vec![ours, application, effective]
}

/// The startup advisor (`LVINUX_NV_PROFILE_CHECK=1`, off by default): a line
/// when the effective heap is 1024 MiB or more, and a warning with the fix
/// when it is the driver's 512 MiB default (or anything below 1024).
pub fn advisor_lines(effective: Option<u32>) -> Vec<String> {
    match effective {
        Some(bytes) if bytes >= bytes_of(1024) => vec![format!(
            "nvidia: shader heap {} (the driver's default is {DEFAULT_HEAP_MIB} MiB)",
            describe(Some(bytes))
        )],
        _ => vec![
            format!(
                "nvidia: the shader heap is {}; ray-traced sessions can exhaust it \
                 (device lost, 0x887A0005)",
                describe(effective)
            ),
            "nvidia: run `lvinux nv-profile --heap 2048` from an administrator prompt to raise it"
                .to_owned(),
        ],
    }
}

/// The executable names `install` registers: this fork's, and the name this
/// program was started as, so a renamed copy still gets the profile. The
/// basename is what NvAPI's application key holds (a path would not match).
pub fn exe_names(own: Option<&str>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in std::iter::once("lvinux.exe").chain(own) {
        let name = name.rsplit(['\\', '/']).next().unwrap_or(name).trim();
        if name.is_empty() {
            continue;
        }
        let name = if name.to_ascii_lowercase().ends_with(".exe") {
            name.to_owned()
        } else {
            format!("{name}.exe")
        };
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// This program's own name, as the driver knows it in the run that matters.
/// (`std::env::current_exe()` is the real path even when host-name emulation
/// changes what the title reads.)
pub fn own_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "lvinux.exe".to_owned())
}

/// The application key `--check` looks up: the running executable's basename,
/// normalised exactly as `install` registers it (the last of [`exe_names`]).
pub fn own_key(own: Option<&str>) -> String {
    exe_names(own)
        .pop()
        .unwrap_or_else(|| "lvinux.exe".to_owned())
}

/// A refused write, said with the fix: NVAPI answers [`INVALID_USER_PRIVILEGE`]
/// outside an administrator prompt, and depending on the driver it does so at
/// the first write (setting, profile, application), not only when the session
/// is saved.
fn write_failed(call: &str, status: i32) -> anyhow::Error {
    if status == INVALID_USER_PRIVILEGE {
        anyhow::anyhow!(
            "{call}: the driver refused the change ({status}): run this from an administrator \
             prompt (right-click Terminal or PowerShell, Run as administrator)"
        )
    } else {
        anyhow::anyhow!("{call} failed ({status})")
    }
}

const UNICODE_LEN: usize = 2048;
type Unicode = [u16; UNICODE_LEN];

const OK: i32 = 0;
const SETTING_NOT_FOUND: i32 = -160;
const PROFILE_NOT_FOUND: i32 = -163;
const EXECUTABLE_NOT_FOUND: i32 = -166;
const INVALID_USER_PRIVILEGE: i32 = -137;

/// An NVAPI structure's `version`: its own size, with the interface version in
/// the high 16 bits (NVAPI's `NVDRS_*_VER1`).
const fn version<T>(v: u32) -> u32 {
    size_of::<T>() as u32 | (v << 16)
}

// The driver's ABI; not every field is read here.
#[allow(dead_code)]
#[repr(C)]
struct Profile {
    version: u32,
    name: Unicode,
    gpu_support: u32,
    is_predefined: u32,
    num_apps: u32,
    num_settings: u32,
}

#[allow(dead_code)] // the driver's ABI; `friendly_name`/`launcher` are written, not read
#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: Unicode,
    friendly_name: Unicode,
    launcher: Unicode,
}

#[allow(dead_code)] // the driver's ABI; only `version`, `id`, `kind` and `current` are used
#[repr(C)]
struct Setting {
    version: u32,
    name: Unicode,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: [u8; 4100],
    current: [u8; 4100],
}

const _: () = assert!(size_of::<Profile>() == 4116);
const _: () = assert!(size_of::<Application>() == 12296);
const _: () = assert!(size_of::<Setting>() == 12320);

fn unicode(s: &str) -> Box<Unicode> {
    let mut out = Box::new([0u16; UNICODE_LEN]);
    for (slot, unit) in out.iter_mut().take(UNICODE_LEN - 1).zip(s.encode_utf16()) {
        *slot = unit;
    }
    out
}

fn from_unicode(s: &Unicode) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

fn zeroed<T>() -> Box<T> {
    // SAFETY: every structure here is plain integers and arrays of them; all zero is valid.
    unsafe { Box::new(std::mem::zeroed()) }
}

#[cfg(not(windows))]
pub fn install(heap: HeapSize) -> Result<()> {
    bail!(
        "`lvinux nv-profile --heap {}` writes an NVIDIA driver profile and needs Windows with \
         NVIDIA's driver; there is nothing to do on this platform",
        heap.mib()
    )
}

#[cfg(not(windows))]
pub fn check() -> Result<()> {
    bail!(
        "`lvinux nv-profile --check` reads an NVIDIA driver profile and needs Windows with \
         NVIDIA's driver; there is nothing to read on this platform"
    )
}

#[cfg(not(windows))]
pub fn remove() -> Result<()> {
    bail!(
        "`lvinux nv-profile --remove` deletes an NVIDIA driver profile and needs Windows with \
         NVIDIA's driver; there is nothing to remove on this platform"
    )
}

/// The opt-in startup check: silent when there is no NVIDIA driver to ask, and
/// never a reason for a run to fail.
#[cfg(not(windows))]
pub fn advise() {}

#[cfg(windows)]
pub use driver::{advise, check, install, remove};

/// The driver half: `nvapi64.dll` loaded at run time and the DRS calls the
/// forks make, in the same order.
#[cfg(windows)]
mod driver {
    use std::ffi::c_void;

    use anyhow::{Result, bail};

    use super::{
        Application, OK, PROFILE, PROFILE_NOT_FOUND, Profile, SETTING_NOT_FOUND,
        SHADER_HEAP_SETTING, Setting, Status, advisor_lines, check_lines, exe_names, from_unicode,
        own_key, own_name, unicode, version, write_failed, zeroed, EXECUTABLE_NOT_FOUND,
        HeapSize,
    };

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    unsafe extern "system" {
        fn LoadLibraryExW(file_name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        // Same signature as `on_wine`'s declaration in main.rs.
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    }

    type Session = *mut c_void;
    type Handle = *mut c_void;

    struct Api {
        create_session: unsafe extern "C" fn(*mut Session) -> i32,
        destroy_session: unsafe extern "C" fn(Session) -> i32,
        load_settings: unsafe extern "C" fn(Session) -> i32,
        save_settings: unsafe extern "C" fn(Session) -> i32,
        find_profile: unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32,
        create_profile: unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32,
        delete_profile: unsafe extern "C" fn(Session, Handle) -> i32,
        create_application: unsafe extern "C" fn(Session, Handle, *mut Application) -> i32,
        find_application:
            unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32,
        set_setting: unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32,
        get_setting: unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32,
        get_profile_info: unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32,
    }

    impl Api {
        fn load() -> Result<Self> {
            let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
            // SAFETY: `name` is NUL-terminated; the other arguments are the
            // documented null reserved pointer and the search flag.
            let module = unsafe {
                LoadLibraryExW(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if module.is_null() {
                bail!("nvapi64.dll is not on this PC: no NVIDIA driver, nothing to do");
            }
            // SAFETY: `module` is a live handle from `LoadLibraryExW`, and the
            // export name is NUL-terminated.
            let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) };
            if query.is_null() {
                bail!("nvapi64.dll has no nvapi_QueryInterface export");
            }
            // SAFETY: `nvapi_QueryInterface` is NVAPI's documented resolver;
            // the export has this signature.
            let query: unsafe extern "C" fn(u32) -> *mut c_void =
                unsafe { std::mem::transmute(query) };
            let get = |id: u32, what: &str| -> Result<*mut c_void> {
                // SAFETY: `query` is the live resolver from the loaded DLL,
                // and `id` is one of NVAPI's documented function ids.
                let f = unsafe { query(id) };
                if f.is_null() {
                    bail!("this NVIDIA driver does not give {what}")
                } else {
                    Ok(f)
                }
            };
            let initialize = get(0x0150_E828, "NvAPI_Initialize")?;
            // SAFETY: the resolver returned NvAPI_Initialize, whose signature
            // is `NvAPI_Status NvAPI_Initialize(void)`.
            let status = unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(initialize)()
            };
            if status != OK {
                bail!("NvAPI_Initialize failed ({status}): no NVIDIA card in use?");
            }
            // SAFETY: every pointer came from `nvapi_QueryInterface` under the
            // id of that function, and each is transmuted to its documented
            // `NvAPI_DRS_*` signature.
            unsafe {
                Ok(Self {
                    create_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Session) -> i32>(get(0x0694_D52E, "NvAPI_DRS_CreateSession")?),
                    destroy_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xDAD9_CFF8, "NvAPI_DRS_DestroySession")?),
                    load_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0x375D_BD6B, "NvAPI_DRS_LoadSettings")?),
                    save_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xFCBC_7E14, "NvAPI_DRS_SaveSettings")?),
                    find_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32>(get(0x7E4A_9A0B, "NvAPI_DRS_FindProfileByName")?),
                    create_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32>(get(0xCC17_6068, "NvAPI_DRS_CreateProfile")?),
                    delete_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle) -> i32>(get(0x1709_3206, "NvAPI_DRS_DeleteProfile")?),
                    create_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Application) -> i32>(get(0x4347_A9DE, "NvAPI_DRS_CreateApplication")?),
                    find_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32>(get(0xEEE5_66B2, "NvAPI_DRS_FindApplicationByName")?),
                    set_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32>(get(0x577D_D202, "NvAPI_DRS_SetSetting")?),
                    get_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32>(get(0x73BF_8338, "NvAPI_DRS_GetSetting")?),
                    get_profile_info: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32>(get(0x61CD_6FD6, "NvAPI_DRS_GetProfileInfo")?),
                })
            }
        }
    }

    struct Drs {
        api: Api,
        session: Session,
    }

    impl Drs {
        fn open() -> Result<Self> {
            let api = Api::load()?;
            let mut session: Session = std::ptr::null_mut();
            // SAFETY: the API is loaded and initialized; `session` is an out
            // parameter for the new session handle.
            let status = unsafe { (api.create_session)(&mut session) };
            if status != OK {
                bail!("NvAPI_DRS_CreateSession failed ({status})");
            }
            let drs = Self { api, session };
            // SAFETY: `session` is the handle `create_session` just made.
            let status = unsafe { (drs.api.load_settings)(drs.session) };
            if status != OK {
                bail!("NvAPI_DRS_LoadSettings failed ({status})");
            }
            Ok(drs)
        }

        fn find_profile(&self, name: &str) -> Result<Option<Handle>> {
            let name = unicode(name);
            let mut handle: Handle = std::ptr::null_mut();
            // SAFETY: `session` is live and `name` is a NUL-terminated
            // NvAPI_UnicodeString; `handle` is the out parameter.
            match unsafe { (self.api.find_profile)(self.session, name.as_ptr(), &mut handle) } {
                OK => Ok(Some(handle)),
                PROFILE_NOT_FOUND => Ok(None),
                status => bail!("NvAPI_DRS_FindProfileByName failed ({status})"),
            }
        }

        fn profile_of(&self, exe: &str) -> Result<Option<(Handle, String)>> {
            let name = unicode(exe);
            let mut handle: Handle = std::ptr::null_mut();
            let mut app = zeroed::<Application>();
            app.version = version::<Application>(1);
            // SAFETY: `session` is live, `name` is NUL-terminated, and `app`
            // is an `NVDRS_APPLICATION` with its version filled in.
            match unsafe {
                (self.api.find_application)(self.session, name.as_ptr(), &mut handle, &mut *app)
            } {
                OK => Ok(Some((handle, self.profile_name(handle)?))),
                EXECUTABLE_NOT_FOUND => Ok(None),
                status => bail!("NvAPI_DRS_FindApplicationByName({exe}) failed ({status})"),
            }
        }

        fn profile_name(&self, handle: Handle) -> Result<String> {
            let mut info = zeroed::<Profile>();
            info.version = version::<Profile>(1);
            // SAFETY: `session` and the profile handle are live; `info` is an
            // `NVDRS_PROFILE` with its version filled in.
            let status = unsafe { (self.api.get_profile_info)(self.session, handle, &mut *info) };
            if status != OK {
                bail!("NvAPI_DRS_GetProfileInfo failed ({status})");
            }
            Ok(from_unicode(&info.name))
        }

        fn heap(&self, profile: Handle) -> Result<Option<u32>> {
            let mut setting = zeroed::<Setting>();
            setting.version = version::<Setting>(1);
            // SAFETY: `session` and the profile handle are live; `setting` is
            // an `NVDRS_SETTING` with its version filled in.
            match unsafe {
                (self.api.get_setting)(self.session, profile, SHADER_HEAP_SETTING, &mut *setting)
            } {
                OK => Ok(Some(u32::from_le_bytes(
                    setting.current[..4].try_into().expect("4 bytes"),
                ))),
                SETTING_NOT_FOUND => Ok(None),
                status => bail!("NvAPI_DRS_GetSetting failed ({status})"),
            }
        }

        fn set_heap(&self, profile: Handle, bytes: u32) -> Result<()> {
            let mut setting = zeroed::<Setting>();
            setting.version = version::<Setting>(1);
            setting.id = SHADER_HEAP_SETTING;
            setting.kind = 0; // NVDRS_DWORD_TYPE
            setting.current[..4].copy_from_slice(&bytes.to_le_bytes());
            // SAFETY: `session` and the profile handle are live; `setting`
            // names the id and type the driver expects.
            let status = unsafe { (self.api.set_setting)(self.session, profile, &mut *setting) };
            if status != OK {
                return Err(write_failed("NvAPI_DRS_SetSetting", status));
            }
            Ok(())
        }

        fn create_profile(&self, name: &str) -> Result<Handle> {
            let mut profile = zeroed::<Profile>();
            profile.version = version::<Profile>(1);
            profile.name = *unicode(name);
            let mut handle: Handle = std::ptr::null_mut();
            // SAFETY: `session` is live; `profile` is an `NVDRS_PROFILE` with
            // its version and name filled in; `handle` is the out parameter.
            let status =
                unsafe { (self.api.create_profile)(self.session, &mut *profile, &mut handle) };
            if status != OK {
                return Err(write_failed("NvAPI_DRS_CreateProfile", status));
            }
            Ok(handle)
        }

        fn add_app(&self, profile: Handle, exe: &str) -> Result<()> {
            let mut app = zeroed::<Application>();
            app.version = version::<Application>(1);
            app.app_name = *unicode(exe);
            app.friendly_name = *unicode(exe);
            // SAFETY: `session` and the profile handle are live; `app` is an
            // `NVDRS_APPLICATION` with its version and names filled in.
            let status =
                unsafe { (self.api.create_application)(self.session, profile, &mut *app) };
            if status != OK {
                let call = format!("NvAPI_DRS_CreateApplication({exe})");
                return Err(write_failed(&call, status));
            }
            Ok(())
        }

        fn delete_profile(&self, profile: Handle) -> Result<()> {
            // SAFETY: `session` and the profile handle are live.
            let status = unsafe { (self.api.delete_profile)(self.session, profile) };
            if status != OK {
                return Err(write_failed("NvAPI_DRS_DeleteProfile", status));
            }
            Ok(())
        }

        fn save(&self) -> Result<()> {
            // SAFETY: `session` is live; saving commits the session's changes.
            match unsafe { (self.api.save_settings)(self.session) } {
                OK => Ok(()),
                status => Err(write_failed("NvAPI_DRS_SaveSettings", status)),
            }
        }

        fn read_status(&self, exe: &str) -> Result<Status> {
            let ours = self
                .find_profile(PROFILE)?
                .map(|handle| self.heap(handle))
                .transpose()?;
            let application = self
                .profile_of(exe)?
                .map(|(handle, name)| self.heap(handle).map(|heap| (name, heap)))
                .transpose()?;
            Ok(Status {
                exe: exe.to_owned(),
                ours,
                application,
            })
        }
    }

    impl Drop for Drs {
        fn drop(&mut self) {
            // SAFETY: the session was made by `create_session` and is
            // destroyed once here, when the value goes out of scope.
            unsafe { (self.api.destroy_session)(self.session) };
        }
    }

    pub fn check() -> Result<()> {
        let drs = Drs::open()?;
        let status = drs.read_status(&own_key(Some(own_name().as_str())))?;
        for line in check_lines(&status) {
            println!("{line}");
        }
        Ok(())
    }

    pub fn install(heap: HeapSize) -> Result<()> {
        let bytes = heap.bytes();
        let drs = Drs::open()?;
        let ours = match drs.find_profile(PROFILE)? {
            Some(handle) => handle,
            None => drs.create_profile(PROFILE)?,
        };
        drs.set_heap(ours, bytes)?;
        for exe in exe_names(Some(own_name().as_str())) {
            match drs.profile_of(&exe)? {
                Some((_, name)) if name == PROFILE => {
                    println!("{exe}: already in \"{PROFILE}\"")
                }
                Some((handle, name)) => {
                    drs.set_heap(handle, bytes)?;
                    println!(
                        "{exe}: is in the profile \"{name}\"; the shader heap is set there \
                         (--remove will not undo that one)"
                    );
                }
                None => {
                    drs.add_app(ours, &exe)?;
                    println!("{exe}: added to \"{PROFILE}\"");
                }
            }
        }
        drs.save()?;
        println!(
            "shader heap set to {} MiB (0x{bytes:08X}). Start the game again for it to apply; \
             `lvinux nv-profile --remove` takes it away.",
            heap.mib()
        );
        Ok(())
    }

    pub fn remove() -> Result<()> {
        let drs = Drs::open()?;
        match drs.find_profile(PROFILE)? {
            Some(handle) => {
                drs.delete_profile(handle)?;
                drs.save()?;
                println!("removed the profile \"{PROFILE}\"; the driver's own settings apply again");
            }
            None => println!("there is no profile \"{PROFILE}\": nothing to remove"),
        }
        Ok(())
    }

    /// The opt-in startup check: read-only, and silent when NVAPI or the
    /// driver is absent so that a start never fails for it.
    pub fn advise() {
        let Some(status) = Drs::open()
            .ok()
            .and_then(|drs| drs.read_status(&own_key(Some(own_name().as_str()))).ok())
        else {
            return;
        };
        for line in advisor_lines(status.effective()) {
            eprintln!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value the fork writes into the driver's DWORD (`current[..4]`):
    /// bytes, not MiB. `python3 -c 'print(hex(1024<<20), hex(2048<<20))'`
    /// gives `0x40000000 0x80000000` (2026-12-11).
    #[test]
    fn heap_sizes_are_written_as_bytes_in_the_drivers_dword() {
        assert_eq!(HeapSize::Mib1024.mib(), 1024);
        assert_eq!(HeapSize::Mib2048.mib(), 2048);
        assert_eq!(HeapSize::Mib1024.bytes(), 0x4000_0000);
        assert_eq!(HeapSize::Mib2048.bytes(), 0x8000_0000);
        assert_eq!(bytes_of(1024), 1024 << 20);
        assert_eq!(super::SHADER_HEAP_SETTING, 0x001A_BC0F, "the driver's setting id");
    }

    /// A typo in the profile name would leave an orphan profile behind on
    /// `--remove`; a typo in the setting id would write another driver setting.
    #[test]
    fn the_profile_name_is_this_forks_and_the_default_is_the_drivers() {
        assert_eq!(PROFILE, "LVInux (shader heap)");
        assert_eq!(DEFAULT_HEAP_MIB, 512);
        assert_eq!(super::SHADER_HEAP_SETTING, 0x001A_BC0F);
    }

    #[test]
    fn exe_names_add_the_extension_and_drop_duplicates() {
        assert_eq!(
            exe_names(Some(r"C:\Games\LVInux\lvinux.exe")),
            ["lvinux.exe"]
        );
        assert_eq!(
            exe_names(Some(r"C:\Games\LVInux\LVInux.EXE")),
            ["lvinux.exe"],
            "case-insensitive duplicate"
        );
        assert_eq!(
            exe_names(Some(r"C:\Games\LVInux\renamed")),
            ["lvinux.exe", "renamed.exe"]
        );
        assert_eq!(exe_names(Some("  ")), ["lvinux.exe"], "empty names are skipped");
        assert_eq!(exe_names(None), ["lvinux.exe"]);
    }

    #[test]
    fn own_key_is_the_basename_install_registers() {
        assert_eq!(own_key(Some(r"C:\Games\LVInux\lvinux.exe")), "lvinux.exe");
        assert_eq!(own_key(Some(r"D:\Portable\renamed")), "renamed.exe");
        assert_eq!(own_key(None), "lvinux.exe");
    }

    #[test]
    fn describe_names_whole_mib_and_the_drivers_default() {
        assert_eq!(describe(Some(1024 << 20)), "1024 MiB (0x40000000)");
        assert_eq!(describe(Some(2048 << 20)), "2048 MiB (0x80000000)");
        assert_eq!(describe(None), "not set (the driver's 512 MiB)");
        // 1_835_008 = 0x1C0000 = 1.75 MiB; a value a byte off is capped at two
        // decimals instead of being understated as "1 MiB".
        assert_eq!(describe(Some(1_835_008)), "1.75 MiB (0x001C0000)");
        assert_eq!(describe(Some(1_835_009)), "1.75 MiB (0x001C0001)");
    }

    #[test]
    fn check_reports_the_profile_and_the_effective_heap() {
        let status = Status {
            exe: "lvinux.exe".to_owned(),
            ours: Some(Some(1024 << 20)),
            application: Some((PROFILE.to_owned(), Some(1024 << 20))),
        };
        assert_eq!(
            check_lines(&status),
            [
                "profile \"LVInux (shader heap)\": shader heap 1024 MiB (0x40000000)",
                "lvinux.exe: in profile \"LVInux (shader heap)\", shader heap 1024 MiB (0x40000000)",
                "effective shader heap: 1024 MiB (0x40000000); the driver's default is 512 MiB",
            ]
        );
        assert_eq!(status.effective(), Some(1024 << 20));
    }

    #[test]
    fn check_reports_an_absent_profile_as_the_drivers_default() {
        let status = Status {
            exe: "lvinux.exe".to_owned(),
            ours: None,
            application: None,
        };
        let lines = check_lines(&status);
        assert_eq!(lines[0], "profile \"LVInux (shader heap)\": absent (nothing of this fork is set)");
        assert_eq!(lines[1], "lvinux.exe: in no profile");
        assert!(lines[2].contains("the driver's 512 MiB"), "{lines:?}");
        assert!(lines[2].contains("--heap 2048"), "{lines:?}");
        assert_eq!(status.effective(), None);
    }

    #[test]
    fn check_shows_a_profile_without_the_setting_as_the_default() {
        let status = Status {
            exe: "lvinux.exe".to_owned(),
            ours: Some(None),
            application: Some(("NVIDIA app profile".to_owned(), None)),
        };
        let lines = check_lines(&status);
        assert_eq!(
            lines[0],
            "profile \"LVInux (shader heap)\": shader heap not set (the driver's 512 MiB)"
        );
        assert_eq!(
            lines[1],
            "lvinux.exe: in profile \"NVIDIA app profile\", shader heap not set (the driver's 512 MiB)"
        );
        assert_eq!(status.effective(), None);
    }

    #[test]
    fn the_advisor_warns_at_the_drivers_default_and_is_quiet_above() {
        let good = advisor_lines(Some(1024 << 20));
        assert_eq!(good.len(), 1, "{good:?}");
        assert!(good[0].contains("1024 MiB"), "{good:?}");

        for under in [None, Some(512 << 20), Some(1023 << 20)] {
            let lines = advisor_lines(under);
            assert_eq!(lines.len(), 2, "{under:?}: {lines:?}");
            assert!(lines[0].contains("0x887A0005"), "{lines:?}");
            assert!(lines[1].contains("--heap 2048"), "{lines:?}");
        }
    }

    #[test]
    fn a_refused_write_asks_for_an_administrator_prompt() {
        let refused = write_failed("NvAPI_DRS_SetSetting", INVALID_USER_PRIVILEGE).to_string();
        assert!(refused.starts_with("NvAPI_DRS_SetSetting"), "{refused}");
        assert!(refused.contains("-137"), "{refused}");
        assert!(refused.contains("administrator prompt"), "{refused}");
        let other = write_failed("NvAPI_DRS_SaveSettings", SETTING_NOT_FOUND).to_string();
        assert_eq!(other, "NvAPI_DRS_SaveSettings failed (-160)");
    }

    /// The three structures are what the driver reads and writes; these sizes
    /// are the forks' assertions (4116, 12296, 12320) and NVAPI's `VER1`
    /// encodes the size in the low 16 bits.
    #[test]
    fn the_driver_structures_have_the_forks_sizes_and_versions() {
        assert_eq!(size_of::<Profile>(), 4116);
        assert_eq!(size_of::<Application>(), 12296);
        assert_eq!(size_of::<Setting>(), 12320);
        assert_eq!(version::<Setting>(1), 12320 | (1 << 16));
        assert_eq!(version::<Profile>(1), 4116 | (1 << 16));
    }
}
