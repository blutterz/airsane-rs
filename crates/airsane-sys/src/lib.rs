//! Low-level bindings to libsane, mirroring the SANE API (`sane.h`).
//!
//! Constants and struct layouts follow the upstream header exactly:
//! <https://gitlab.com/sane-project/backends/-/blob/master/include/sane/sane.h>
//! (`SANE_Option_Descriptor` carries `title`/`desc` and stores its constraint
//! as a *pointer*, so a hand-rolled layout would silently read garbage.)
//!
//! Two backends, selected at runtime via [`ops()`]:
//! - `link`: C symbols resolved from `libsane.so.1`/`libsane.so` via `dlopen`
//!   on first use — no link-time dependency, and the binary still runs (with a
//!   clear error) on a machine without libsane.
//! - `stub`: a pure-Rust fake backend for hardware-free development.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::{c_char, c_void};

pub type SANE_Word = i32;
pub type SANE_Int = i32;
pub type SANE_Bool = i32;
/// 16.16 fixed point.
pub type SANE_Fixed = i32;
pub type SANE_Byte = u8;
/// `char` on every target we run on (x86_64/aarch64 Linux).
pub type SANE_Char = c_char;
pub type SANE_String = *mut c_char;
pub type SANE_String_Const = *const c_char;

pub const SANE_TRUE: SANE_Bool = 1;
pub const SANE_FALSE: SANE_Bool = 0;

/// Version reported to `sane_init` / returned by backends, e.g. 0x010100 == 1.1.0.
pub fn version_code(major: u8, minor: u8, build: u8) -> SANE_Int {
    ((major as SANE_Int) << 16) | ((minor as SANE_Int) << 8) | build as SANE_Int
}

pub type SANE_Status = SANE_Int;

pub const SANE_STATUS_GOOD: SANE_Status = 0;
pub const SANE_STATUS_UNSUPPORTED: SANE_Status = 1;
pub const SANE_STATUS_CANCELLED: SANE_Status = 2;
pub const SANE_STATUS_DEVICE_BUSY: SANE_Status = 3;
/// "data is invalid (includes no dev at open)" — also our not-found code.
pub const SANE_STATUS_INVAL: SANE_Status = 4;
pub const SANE_STATUS_EOF: SANE_Status = 5;
pub const SANE_STATUS_JAMMED: SANE_Status = 6;
pub const SANE_STATUS_NO_DOCS: SANE_Status = 7;
pub const SANE_STATUS_COVER_OPEN: SANE_Status = 8;
pub const SANE_STATUS_IO_ERROR: SANE_Status = 9;
pub const SANE_STATUS_NO_MEM: SANE_Status = 10;
pub const SANE_STATUS_ACCESS_DENIED: SANE_Status = 11;
pub const SANE_STATUS_WARMING_UP: SANE_Status = 12;
pub const SANE_STATUS_HW_LOCKED: SANE_Status = 13;

/// Statuses that mean the device is no longer usable (went offline, unplugged).
pub fn status_is_gone(status: SANE_Status) -> bool {
    matches!(
        status,
        SANE_STATUS_IO_ERROR
            | SANE_STATUS_NO_MEM
            | SANE_STATUS_ACCESS_DENIED
            | SANE_STATUS_INVAL
            | SANE_STATUS_NO_DOCS
    )
}

/// True for the paper-path conditions eSCL must surface as 409 Conflict.
pub fn status_is_paper_issue(status: SANE_Status) -> bool {
    matches!(
        status,
        SANE_STATUS_JAMMED | SANE_STATUS_NO_DOCS | SANE_STATUS_COVER_OPEN
    )
}

pub fn status_str(status: SANE_Status) -> &'static str {
    match status {
        SANE_STATUS_GOOD => "Success",
        SANE_STATUS_UNSUPPORTED => "Unsupported",
        SANE_STATUS_CANCELLED => "Cancelled",
        SANE_STATUS_DEVICE_BUSY => "Device busy",
        SANE_STATUS_INVAL => "Invalid",
        SANE_STATUS_EOF => "End of file",
        SANE_STATUS_JAMMED => "Document feeder jammed",
        SANE_STATUS_NO_DOCS => "Document feeder out of documents",
        SANE_STATUS_COVER_OPEN => "Scanner cover is open",
        SANE_STATUS_IO_ERROR => "Error during device I/O",
        SANE_STATUS_NO_MEM => "Out of memory",
        SANE_STATUS_ACCESS_DENIED => "Access to resource has been denied",
        SANE_STATUS_WARMING_UP => "Lamp not ready, please retry",
        SANE_STATUS_HW_LOCKED => "Scanner mechanism locked for transport",
        _ => "Unknown status",
    }
}

pub type SANE_ValueType = SANE_Word;
pub const SANE_TYPE_BOOL: SANE_ValueType = 0;
pub const SANE_TYPE_INT: SANE_ValueType = 1;
pub const SANE_TYPE_FIXED: SANE_ValueType = 2;
pub const SANE_TYPE_STRING: SANE_ValueType = 3;
pub const SANE_TYPE_BUTTON: SANE_ValueType = 4;
pub const SANE_TYPE_GROUP: SANE_ValueType = 5;

pub type SANE_Unit = SANE_Word;
pub const SANE_UNIT_NONE: SANE_Unit = 0;
pub const SANE_UNIT_PIXEL: SANE_Unit = 1;
pub const SANE_UNIT_BIT: SANE_Unit = 2;
pub const SANE_UNIT_MM: SANE_Unit = 3;
pub const SANE_UNIT_DPI: SANE_Unit = 4;
pub const SANE_UNIT_PERCENT: SANE_Unit = 5;
pub const SANE_UNIT_MICROSECOND: SANE_Unit = 6;

pub type SANE_Action = SANE_Word;
pub const SANE_ACTION_GET_VALUE: SANE_Action = 0;
pub const SANE_ACTION_SET_VALUE: SANE_Action = 1;
pub const SANE_ACTION_SET_AUTO: SANE_Action = 2;

pub const SANE_CAP_SOFT_SELECT: SANE_Word = 1 << 0;
pub const SANE_CAP_HARD_SELECT: SANE_Word = 1 << 1;
pub const SANE_CAP_SOFT_DETECT: SANE_Word = 1 << 2;
pub const SANE_CAP_EMULATED: SANE_Word = 1 << 3;
pub const SANE_CAP_AUTOMATIC: SANE_Word = 1 << 4;
pub const SANE_CAP_INACTIVE: SANE_Word = 1 << 5;
pub const SANE_CAP_ADVANCED: SANE_Word = 1 << 6;

pub const fn SANE_OPTION_IS_ACTIVE(cap: SANE_Word) -> bool {
    (cap & SANE_CAP_INACTIVE) == 0
}
pub const fn SANE_OPTION_IS_SETTABLE(cap: SANE_Word) -> bool {
    (cap & SANE_CAP_SOFT_SELECT) != 0
}
pub const fn SANE_OPTION_IS_READONLY(cap: SANE_Word) -> bool {
    !SANE_OPTION_IS_SETTABLE(cap) && (cap & SANE_CAP_SOFT_DETECT) != 0
}

pub const SANE_INFO_INEXACT: SANE_Int = 1 << 0;
pub const SANE_INFO_RELOAD_OPTIONS: SANE_Int = 1 << 1;
pub const SANE_INFO_RELOAD_PARAMS: SANE_Int = 1 << 2;

pub type SANE_Frame = SANE_Word;
pub const SANE_FRAME_GRAY: SANE_Frame = 0;
pub const SANE_FRAME_RGB: SANE_Frame = 1;
pub const SANE_FRAME_RED: SANE_Frame = 2;
pub const SANE_FRAME_GREEN: SANE_Frame = 3;
pub const SANE_FRAME_BLUE: SANE_Frame = 4;

pub type SANE_Constraint_Type = SANE_Word;
pub const SANE_CONSTRAINT_NONE: SANE_Constraint_Type = 0;
pub const SANE_CONSTRAINT_RANGE: SANE_Constraint_Type = 1;
pub const SANE_CONSTRAINT_WORD_LIST: SANE_Constraint_Type = 2;
pub const SANE_CONSTRAINT_STRING_LIST: SANE_Constraint_Type = 3;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SANE_Device {
    pub name: SANE_String_Const,
    pub vendor: SANE_String_Const,
    pub model: SANE_String_Const,
    pub stype: SANE_String_Const,
}

// Raw-pointer fields are just addresses into backend-owned static strings.
unsafe impl Send for SANE_Device {}
unsafe impl Sync for SANE_Device {}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SANE_Range {
    pub min: SANE_Word,
    pub max: SANE_Word,
    pub quant: SANE_Word,
}

#[repr(C)]
pub union SANE_Constraint {
    pub string_list: *const SANE_String_Const,
    pub word_list: *const SANE_Word,
    pub range: *const SANE_Range,
}

impl Clone for SANE_Constraint {
    fn clone(&self) -> Self {
        *self
    }
}
impl Copy for SANE_Constraint {}

// SAFETY: a constraint is a read-only pointer into backend memory.
unsafe impl Send for SANE_Constraint {}
unsafe impl Sync for SANE_Constraint {}

/// Field order and types must match `sane.h` exactly.
#[repr(C)]
pub struct SANE_Option_Descriptor {
    pub name: SANE_String_Const,
    pub title: SANE_String_Const,
    pub desc: SANE_String_Const,
    pub value_type: SANE_ValueType,
    pub unit: SANE_Unit,
    pub size: SANE_Int,
    pub cap: SANE_Int,
    pub constraint_type: SANE_Constraint_Type,
    pub constraint: SANE_Constraint,
}

impl Clone for SANE_Option_Descriptor {
    fn clone(&self) -> Self {
        *self
    }
}
impl Copy for SANE_Option_Descriptor {}

// SAFETY: descriptors are backend-owned, read-only data.
unsafe impl Send for SANE_Option_Descriptor {}
unsafe impl Sync for SANE_Option_Descriptor {}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SANE_Parameters {
    pub format: SANE_Frame,
    pub last_frame: SANE_Bool,
    pub bytes_per_line: SANE_Int,
    pub pixels_per_line: SANE_Int,
    pub lines: SANE_Int,
    pub depth: SANE_Int,
}

#[inline]
pub fn SANE_FIX(v: f64) -> SANE_Fixed {
    // C truncates toward zero; mirror that for negative fixed values.
    (v * 65536.0) as SANE_Fixed
}

#[inline]
pub fn SANE_UNFIX(v: SANE_Fixed) -> f64 {
    v as f64 / 65536.0
}

/// Opaque handle from `sane_open`. Backend state is tied to the thread that
/// opened it, so this is deliberately neither `Send` nor `Sync`: airsane-sane
/// keeps a handle on exactly one worker thread for its whole life, including
/// the final `sane_cancel`/`sane_close`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct SANE_Handle(pub *mut c_void);

pub type FnSaneInit = unsafe extern "C" fn(*mut SANE_Int, *const c_void) -> SANE_Status;
pub type FnSaneExit = unsafe extern "C" fn();
pub type FnSaneGetDevices =
    unsafe extern "C" fn(*mut *const *const SANE_Device, SANE_Bool) -> SANE_Status;
pub type FnSaneOpen = unsafe extern "C" fn(SANE_String_Const, *mut SANE_Handle) -> SANE_Status;
pub type FnSaneClose = unsafe extern "C" fn(SANE_Handle);
pub type FnSaneGetOptionDescriptor =
    unsafe extern "C" fn(SANE_Handle, SANE_Int) -> *const SANE_Option_Descriptor;
pub type FnSaneControlOption = unsafe extern "C" fn(
    SANE_Handle,
    SANE_Int,
    SANE_Action,
    *mut c_void,
    *mut SANE_Int,
) -> SANE_Status;
pub type FnSaneGetParameters =
    unsafe extern "C" fn(SANE_Handle, *mut SANE_Parameters) -> SANE_Status;
pub type FnSaneStart = unsafe extern "C" fn(SANE_Handle) -> SANE_Status;
pub type FnSaneRead =
    unsafe extern "C" fn(SANE_Handle, *mut SANE_Byte, SANE_Int, *mut SANE_Int) -> SANE_Status;
pub type FnSaneCancel = unsafe extern "C" fn(SANE_Handle);
pub type FnSaneStrstatus = unsafe extern "C" fn(SANE_Status) -> SANE_String_Const;

/// The subset of the SANE API AirSane needs, as a dispatch table so the real
/// library and the test stub share one interface.
pub struct SaneOps {
    pub init: FnSaneInit,
    pub exit: FnSaneExit,
    pub get_devices: FnSaneGetDevices,
    pub open: FnSaneOpen,
    pub close: FnSaneClose,
    pub get_option_descriptor: FnSaneGetOptionDescriptor,
    pub control_option: FnSaneControlOption,
    pub get_parameters: FnSaneGetParameters,
    pub start: FnSaneStart,
    pub read: FnSaneRead,
    pub cancel: FnSaneCancel,
    pub strstatus: FnSaneStrstatus,
}

/// Where the active [`ops()`] table comes from, for logging/diagnostics.
pub fn backend_name() -> Option<&'static str> {
    #[cfg(feature = "stub")]
    return Some("stub");
    #[cfg(all(not(feature = "stub"), feature = "link"))]
    return crate::link::loaded_from();
    #[cfg(not(any(feature = "stub", feature = "link")))]
    return None;
}

/// `stub` wins when compiled in, otherwise the dlopen'd libsane.
pub fn ops() -> Option<&'static SaneOps> {
    #[cfg(feature = "stub")]
    return Some(&crate::stub::OPS);
    #[cfg(all(not(feature = "stub"), feature = "link"))]
    return crate::link::ops();
    #[cfg(all(not(feature = "stub"), not(feature = "link")))]
    return None;
}

#[cfg(feature = "link")]
mod link;
#[cfg(feature = "stub")]
pub mod stub;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_point_roundtrip() {
        assert_eq!(SANE_UNFIX(SANE_FIX(300.0)), 300.0);
        assert_eq!(SANE_FIX(1.0), 65536);
        assert_eq!(SANE_UNFIX(-65536), -1.0);
    }

    #[test]
    fn gone_statuses_are_recognised() {
        assert!(status_is_gone(SANE_STATUS_IO_ERROR));
        assert!(!status_is_gone(SANE_STATUS_DEVICE_BUSY));
        assert!(status_is_paper_issue(SANE_STATUS_COVER_OPEN));
    }
}
