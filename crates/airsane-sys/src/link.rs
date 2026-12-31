//! libsane loaded at runtime via `dlopen` — no link-time dependency, so the
//! daemon builds and runs (with a clear error) on machines without libsane.

use crate::*;
use std::ffi::CStr;
use std::sync::OnceLock;

#[cfg(target_os = "macos")]
const LIB_NAMES: &[&str] = &[
    "/opt/homebrew/opt/sane-backends/lib/libsane.1.dylib",
    "/usr/local/opt/sane-backends/lib/libsane.1.dylib",
    "/opt/homebrew/lib/libsane.1.dylib",
    "/usr/local/lib/libsane.1.dylib",
    "libsane.1.dylib",
    "libsane.dylib",
    "libsane",
];
#[cfg(not(target_os = "macos"))]
const LIB_NAMES: &[&str] = &["libsane.so.1", "libsane.so"];

struct Loaded {
    /// Keeps the dlopen handle alive for the process lifetime: dropping it
    /// unmaps the library and invalidates every pointer in `ops`.
    _lib: libloading::Library,
    ops: SaneOps,
    from: &'static str,
}

fn load() -> Option<&'static Loaded> {
    static CACHE: OnceLock<Option<Loaded>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            for name in LIB_NAMES {
                let Ok(lib) = (unsafe { libloading::Library::new(*name) }) else {
                    continue;
                };
                macro_rules! sym {
                    ($fname:literal, $ty:ty) => {{
                        let s: libloading::Symbol<$ty> = unsafe { lib.get($fname) }.ok()?;
                        unsafe { std::mem::transmute_copy(&*s) }
                    }};
                }
                let ops = SaneOps {
                    init: sym!(b"sane_init", FnSaneInit),
                    exit: sym!(b"sane_exit", FnSaneExit),
                    get_devices: sym!(b"sane_get_devices", FnSaneGetDevices),
                    open: sym!(b"sane_open", FnSaneOpen),
                    close: sym!(b"sane_close", FnSaneClose),
                    get_option_descriptor: sym!(
                        b"sane_get_option_descriptor",
                        FnSaneGetOptionDescriptor
                    ),
                    control_option: sym!(b"sane_control_option", FnSaneControlOption),
                    get_parameters: sym!(b"sane_get_parameters", FnSaneGetParameters),
                    start: sym!(b"sane_start", FnSaneStart),
                    read: sym!(b"sane_read", FnSaneRead),
                    cancel: sym!(b"sane_cancel", FnSaneCancel),
                    strstatus: sym!(b"sane_strstatus", FnSaneStrstatus),
                };
                // A library that loads but refuses sane_init is not usable;
                // probing once keeps a wrong-ABI stub from looking like a
                // working backend. airsane-sane takes its own reference later.
                let mut vc: SANE_Int = 0;
                if unsafe { (ops.init)(&mut vc, std::ptr::null()) } != SANE_STATUS_GOOD {
                    continue;
                }
                return Some(Loaded {
                    _lib: lib,
                    ops,
                    from: name,
                });
            }
            None
        })
        .as_ref()
}

pub fn ops() -> Option<&'static SaneOps> {
    load().map(|l| &l.ops)
}

/// Which library file was resolved, for logging.
pub fn loaded_from() -> Option<&'static str> {
    load().map(|l| l.from)
}

/// Backend status text, falling back to the built-in table.
pub fn strstatus(ops: &SaneOps, status: SANE_Status) -> String {
    let p = unsafe { (ops.strstatus)(status) };
    if p.is_null() {
        return status_str(status).to_string();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
