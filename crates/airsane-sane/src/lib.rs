//! Safe SANE wrapper: device enumeration, the option model, and the per-device
//! worker thread that owns every handle.
//!
//! Why the worker thread exists: SANE backends are not thread-safe. A handle
//! must be used — and closed — by the thread that opened it, and `epsonds`
//! keeps libusb state that it frees itself when the device vanishes. AirSane's
//! C++ original breaks this on the purge path: `PurgeThread` drops the last
//! `ScanJob` reference, so `~ScanJob` destroys the session on the *purge*
//! thread after the job's own worker has already been joined, calling
//! `sane_cancel`/`sane_close` from the wrong thread on a half-destroyed
//! backend. That is the crash this daemon is built to make unrepresentable.
//!
//! Here it is unrepresentable by construction: `Device` is `!Send`, it is
//! created inside the worker thread, and only the worker can touch it. Code on
//! other threads sends a closure *into* the worker and waits for the result.
//! The single deliberate cross-thread call is `request_cancel`, which the SANE
//! API sanctions for unsticking a blocked `sane_read`.

mod device;
mod worker;

// What is plugged in, according to the operating system. Read without the backend, so the
// process that answers the LAN can be told a scanner has gone without being the one to open
// a device and find out the hard way.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod uevent;

// Linux netlink socket shared by the USB and address watchers.
// Apart from `uevent` because the address watcher binds a different protocol over the same
// three calls, and a second copy of a netlink structure is a mistake neither can see.
#[cfg(target_os = "linux")]
pub mod netlink;

// The framing is only spoken to a child process, so where the boundary is
// impossible its tests are the only caller.
#[cfg_attr(not(unix), allow(dead_code))]
mod wire;

#[cfg(unix)]
mod child;
#[cfg(unix)]
mod proxy;

pub use device::{
    help_text, Constraint, Device, Frame, Kind, OptionDescriptor, Unit, Value,
};
pub use worker::{SaneError, SaneWorker, WorkerGone};

/// The process boundary: `Proxy` is the daemon's handle, `child_main` the entry
/// point of the process that holds one. Both are Unix-only because the boundary
/// is a descriptor handed across `exec`; where they are absent, callers keep
/// using [`SaneWorker`] and take the backend's crash themselves.
#[cfg(unix)]
pub use child::child_main;
#[cfg(unix)]
pub use child::child_probe_main;
#[cfg(unix)]
pub use proxy::Proxy;

/// The raw C API, re-exported so callers can match on statuses without taking
/// a direct dependency on `airsane-sys`.
pub use airsane_sys as sys;

/// The daemon's handle on one device, whichever side of the boundary it lives on:
/// another process where a backend can be survived, a thread's where there is no
/// descriptor handoff. Both answer the same calls, and both keep the thread rule
/// that made the split worth having, so the code that scans does not ask which.
#[cfg(unix)]
pub type Handle = Proxy;
#[cfg(not(unix))]
pub type Handle = SaneWorker;

/// Take `device` for as long as the returned handle lives.
///
/// Nothing waits for `sane_open` beyond the first request: where the handle is a
/// child process, a device that will not open is answered with the backend's own
/// status rather than with a dead pipe.
pub fn open(device: &str) -> Result<Handle, SaneError> {
    Handle::start(device)
}

/// [`open`], with the program that is to hold the device named.
///
/// That is the same binary the daemon runs — a test says so with
/// `CARGO_BIN_EXE_airsand` — and naming it is what lets the scan path be driven
/// against the stub backend with no scanner in front of anyone. Where the handle
/// is a thread rather than a process, there is no program to name and the
/// argument means nothing.
pub fn open_as(program: Option<&std::path::Path>, device: &str) -> Result<Handle, SaneError> {
    #[cfg(unix)]
    if let Some(program) = program {
        return Proxy::with_program(program, device);
    }
    let _ = program;
    Handle::start(device)
}

use airsane_sys::*;
use std::ffi::CStr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

/// A scanner as reported by the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Backend name, e.g. `epsonds:e00...:0F:SCANNER`.
    pub name: String,
    pub vendor: String,
    pub model: String,
    /// Device type as `scanimage -L' prints it, e.g. "flatbed scanner".
    pub stype: String,
}

static INIT: AtomicI32 = AtomicI32::new(0);
static INIT_LOCK: Mutex<()> = Mutex::new(());

/// Reference-counted `sane_init`. AirSane keeps SANE initialized for the
/// process lifetime unless `persistent-sane-init=false`.
pub fn init() -> Result<InitGuard, i32> {
    let ops = ops().ok_or(-1)?;
    let _lock = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = INIT.load(Ordering::SeqCst);
    if prev == 0 {
        let mut version = 0;
        let status = unsafe { (ops.init)(&mut version, std::ptr::null()) };
        if status != SANE_STATUS_GOOD {
            return Err(status);
        }
    }
    INIT.fetch_add(1, Ordering::SeqCst);
    drop(_lock);
    Ok(InitGuard { _private: () })
}

pub fn version() -> Option<&'static str> {
    airsane_sys::backend_name()
}

/// Is any backend reachable at all?
pub fn backend_available() -> bool {
    ops().is_some()
}

/// Why [`backend_available`] is false, for a startup message.
pub fn backend_error() -> Option<String> {
    if backend_available() {
        return None;
    }
    #[cfg(target_os = "macos")]
    return Some(
        "libsane not found (tried Homebrew and dyld library paths); install it with \
         `brew install sane-backends`"
            .to_string(),
    );
    #[cfg(not(target_os = "macos"))]
    Some(
        "libsane not found (tried libsane.so.1, libsane.so); install libsane-dev \
         or rebuild with the `stub` backend"
            .to_string(),
    )
}

pub struct InitGuard {
    _private: (),
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        let Some(ops) = ops() else { return };
        let _lock = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if INIT.fetch_sub(1, Ordering::SeqCst) <= 1 {
            INIT.store(0, Ordering::SeqCst);
            unsafe { (ops.exit)() };
        }
    }
}

pub(crate) fn as_string(p: SANE_String_Const) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Status text from the backend where possible.
pub fn status_text(status: SANE_Status) -> String {
    match ops() {
        Some(ops) => {
            let p = unsafe { (ops.strstatus)(status) };
            if p.is_null() {
                status_str(status).to_string()
            } else {
                unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
            }
        }
        None => status_str(status).to_string(),
    }
}

/// What the backend is called and which scanners it reports.
///
/// `reason` is only looked at when `version` is `None` — the loader's own words
/// about a library that is not there — or when the enumeration failed after the
/// library was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub version: Option<String>,
    pub reason: Option<String>,
    pub devices: Vec<DeviceInfo>,
}

/// Ask the backend here, in this process.
///
/// Only the process that is allowed to die for the asking should call it: on Unix
/// that is the child [`probe`] starts, and the daemon proper never reaches this
/// function.
pub(crate) fn probe_here(local_only: bool) -> Probe {
    let version = || version().map(str::to_string);
    match enumerate(local_only) {
        Ok(devices) => Probe {
            version: version(),
            reason: None,
            devices,
        },
        // -1 is `enumerate`'s own code for "there is no library to ask".
        Err(-1) => Probe {
            version: None,
            reason: backend_error(),
            devices: Vec::new(),
        },
        Err(status) => Probe {
            version: version(),
            reason: Some(status_text(status)),
            devices: Vec::new(),
        },
    }
}

/// The backend's answer, gathered in a process a backend can take down without
/// taking this one with it.
#[cfg(unix)]
pub use proxy::probe;

/// Where there is no descriptor handoff, the caller keeps the backend's crash.
#[cfg(not(unix))]
pub fn probe(local_only: bool) -> Result<Probe, SaneError> {
    Ok(probe_here(local_only))
}

/// Enumerate scanners. Hold an [`InitGuard`] for the duration.
pub fn enumerate(local_only: bool) -> Result<Vec<DeviceInfo>, i32> {
    let ops = ops().ok_or(-1)?;
    let _guard = init()?;
    let mut list: *const *const SANE_Device = std::ptr::null();
    let status =
        unsafe { (ops.get_devices)(&mut list, if local_only { SANE_TRUE } else { SANE_FALSE }) };
    if status != SANE_STATUS_GOOD {
        return Err(status);
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    unsafe {
        while !(*list.add(i)).is_null() {
            let d = *list.add(i);
            out.push(DeviceInfo {
                name: as_string((*d).name),
                vendor: as_string((*d).vendor),
                model: as_string((*d).model),
                stype: as_string((*d).stype),
            });
            i += 1;
        }
    }
    Ok(out)
}
