//! Pure-Rust fake SANE backend, for developing the HTTP/eSCL layers and for
//! exercising the device-disconnect paths without scanner hardware.
//!
//! Two devices: `stub:flat` (flatbed only) and `stub:adf` (ADF + duplex).
//!
//! Environment knobs (read on first use):
//! - `STUB_DISCONNECT_AFTER=N` — after N `sane_read` calls the session returns
//!   `SANE_STATUS_IO_ERROR` and the device vanishes from `sane_get_devices`,
//!   simulating a scanner going offline mid-scan.
//! - `STUB_HANG=1` — `sane_read` blocks until `sane_cancel` is called, to
//!   exercise the cross-thread cancel path.
//! - `STUB_DEAF=1` — the same blocked `sane_read`, with `sane_cancel` ignored:
//!   the thread stays inside the backend however the daemon behaves, which is
//!   the state a `SIGKILL` must not land in.

use crate::*;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::{Mutex, OnceLock};

const PAGE_COUNT: i32 = 3;

#[derive(Clone, Copy)]
struct DeviceSpec {
    name: &'static str,
    vendor: &'static str,
    model: &'static str,
    stype: &'static str,
    has_adf: bool,
    has_duplex: bool,
}

const DEVICES: &[DeviceSpec] = &[
    DeviceSpec {
        name: "stub:flat",
        vendor: "AirSane",
        model: "Stub Flatbed",
        stype: "flatbed scanner",
        has_adf: false,
        has_duplex: false,
    },
    DeviceSpec {
        name: "stub:adf",
        vendor: "AirSane",
        model: "Stub ADF",
        stype: "sheet-fed scanner",
        has_adf: true,
        has_duplex: true,
    },
];

/// A 1-inch square frame scaled by resolution/mode: at 300 dpi RGB that is
/// 300x300x3 = 270 KB — enough to exercise chunking, small enough for tests.
fn frame_for(dpi: i32, mode: &str) -> SANE_Parameters {
    let (format, channels) = match mode {
        "Lineart" | "Gray" => (SANE_FRAME_GRAY, 1usize),
        _ => (SANE_FRAME_RGB, 3usize),
    };
    let n = dpi.clamp(50, 1200);
    SANE_Parameters {
        format,
        last_frame: SANE_TRUE,
        bytes_per_line: (n * channels as i32).max(1),
        pixels_per_line: n,
        lines: n,
        depth: 8,
    }
}

/// Stable `SANE_Device` array; SANE requires these pointers to outlive the call.
fn device_structs() -> &'static [SANE_Device] {
    static ARR: OnceLock<Box<[SANE_Device]>> = OnceLock::new();
    ARR.get_or_init(|| {
        DEVICES
            .iter()
            .map(|d| {
                // Leaked so every field stays valid for the process lifetime.
                let c = |s: &str| CString::new(s).unwrap().into_raw();
                SANE_Device {
                    name: c(d.name),
                    vendor: c(d.vendor),
                    model: c(d.model),
                    stype: c(d.stype),
                }
            })
            .collect()
    })
}

struct Env {
    disconnect_after: Option<usize>,
    hang: bool,
    deaf: bool,
    /// `STUB_REFUSE_OPEN=<epoch ms>`: every open asked for before that instant is
    /// refused with `IO_ERROR`, which is what this box's `epsonscan2` answers with
    /// while the process that scanned the page before is still leaving it.
    ///
    /// The deadline is a wall clock rather than a counter because the daemon opens the
    /// device from a fresh process each time, and a fake that counts inside itself
    /// forgets on every exit — which is the one thing this window is made of.
    refuse_open: Option<u64>,
}

fn env() -> &'static Env {
    static E: OnceLock<Env> = OnceLock::new();
    E.get_or_init(|| Env {
        disconnect_after: std::env::var("STUB_DISCONNECT_AFTER")
            .ok()
            .and_then(|v| v.parse().ok()),
        hang: std::env::var("STUB_HANG").is_ok(),
        deaf: std::env::var("STUB_DEAF").is_ok(),
        refuse_open: std::env::var("STUB_REFUSE_OPEN")
            .ok()
            .and_then(|v| v.parse().ok()),
    })
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// session
// ---------------------------------------------------------------------------

enum Value {
    Int(i32),
    Fixed(SANE_Fixed),
    Bool(SANE_Bool),
    Str(CString),
    Button,
}

struct Session {
    spec: DeviceSpec,
    values: Vec<Value>,
    descriptors: Box<[SANE_Option_Descriptor]>,
    /// Backs the pointer fields inside `descriptors`. All three containers are
    /// finalized (boxed) before any pointer is taken from them, so nothing
    /// reallocates afterwards — SANE expects descriptor storage to be stable.
    _strings: Box<[CString]>,
    _lists: Box<[Vec<SANE_String_Const>]>,
    _ranges: Box<[SANE_Range]>,
    started: bool,
    cancelled: bool,
    inexact: bool,
    page: i32,
    params: Option<SANE_Parameters>,
    line: i32,
    line_off: usize,
    reads: usize,
    /// Set inside `read` while the registry lock is held and acted on by
    /// `stub_read` after it drops, to avoid re-entrant locking.
    disconnect_now: bool,
}

struct Desc {
    name: &'static str,
    title: &'static str,
    desc: &'static str,
    vtype: SANE_ValueType,
    unit: SANE_Unit,
    cap: SANE_Word,
    size: SANE_Int,
    range: Option<SANE_Range>,
    list: Option<Vec<&'static str>>,
}

/// Where one descriptor's strings landed inside the `strings` container.
struct Slots {
    name: usize,
    title: usize,
    desc: usize,
    list: Option<(usize, usize)>,
}

impl Session {
    fn new(spec: DeviceSpec) -> Self {
        let settable = SANE_CAP_SOFT_SELECT | SANE_CAP_SOFT_DETECT;
        let mut descs = vec![
            Desc {
                name: "stub",
                title: "Stub Backend",
                desc: "Options for the AirSane stub backend.",
                vtype: SANE_TYPE_GROUP,
                unit: SANE_UNIT_NONE,
                cap: settable,
                size: 0,
                range: None,
                list: None,
            },
            Desc {
                name: "mode",
                title: "Scan Mode",
                desc: "Selects the scan mode (e.g., lineart, monochrome, or color).",
                vtype: SANE_TYPE_STRING,
                unit: SANE_UNIT_NONE,
                cap: settable,
                size: 32,
                range: None,
                list: Some(vec!["Lineart", "Gray", "Color"]),
            },
            Desc {
                // For SANE_TYPE_INT the range holds plain integers, not fixed point.
                name: "resolution",
                title: "Scan Resolution",
                desc: "Scan resolution of acquired image in dots per inch.",
                vtype: SANE_TYPE_INT,
                unit: SANE_UNIT_DPI,
                cap: settable,
                size: 4,
                range: Some(SANE_Range {
                    min: 50,
                    max: 1200,
                    quant: 50,
                }),
                list: None,
            },
        ];
        if spec.has_adf {
            let mut sources = vec!["Flatbed", "ADF"];
            if spec.has_duplex {
                sources.push("ADF Duplex");
            }
            descs.push(Desc {
                name: "source",
                title: "Scanner Source",
                desc: "Selects the scan source (such as a document-feeder).",
                vtype: SANE_TYPE_STRING,
                unit: SANE_UNIT_NONE,
                cap: settable,
                size: 32,
                range: None,
                list: Some(sources),
            });
        }
        for (geo, title) in [
            ("tl-x", "Top-left x position"),
            ("tl-y", "Top-left y position"),
            ("br-x", "Bottom-right x position"),
            ("br-y", "Bottom-right y position"),
        ] {
            descs.push(Desc {
                name: geo,
                title,
                desc: "Position of a corner of the scan area.",
                vtype: SANE_TYPE_FIXED,
                unit: SANE_UNIT_MM,
                cap: settable,
                size: 4,
                // Fixed-point ranges do use SANE_FIX.
                range: Some(SANE_Range {
                    min: SANE_FIX(0.0),
                    max: SANE_FIX(297.0),
                    quant: 0,
                }),
                list: None,
            });
        }
        descs.push(Desc {
            name: "batch-scan",
            title: "Batch Scan",
            desc: "Produce multiple pages per start call.",
            vtype: SANE_TYPE_BOOL,
            unit: SANE_UNIT_NONE,
            cap: settable,
            size: 4,
            range: None,
            list: None,
        });
        descs.push(Desc {
            name: "test-page",
            title: "Test Page",
            desc: "Produce a test page.",
            vtype: SANE_TYPE_BUTTON,
            unit: SANE_UNIT_NONE,
            cap: SANE_CAP_SOFT_SELECT,
            size: 0,
            range: None,
            list: None,
        });

        // 1. Finalize every string, recording where each desc's parts landed.
        let mut strings: Vec<CString> = Vec::new();
        let mut slots: Vec<Slots> = Vec::with_capacity(descs.len());
        for d in &descs {
            let list = d
                .list
                .as_ref()
                .map(|items| (strings.len() + 3, items.len()));
            slots.push(Slots {
                name: strings.len(),
                title: strings.len() + 1,
                desc: strings.len() + 2,
                list,
            });
            strings.push(CString::new(d.name).unwrap());
            strings.push(CString::new(d.title).unwrap());
            strings.push(CString::new(d.desc).unwrap());
            if let Some(items) = &d.list {
                for i in items {
                    strings.push(CString::new(*i).unwrap());
                }
            }
        }
        let strings: Box<[CString]> = strings.into_boxed_slice();

        // 2. Finalize ranges and null-terminated string lists.
        let mut ranges: Vec<SANE_Range> = Vec::new();
        let mut lists: Vec<Vec<SANE_String_Const>> = Vec::new();
        for s in &slots {
            if let Some(span) = s.list {
                let mut v: Vec<SANE_String_Const> = Vec::with_capacity(span.1 + 1);
                for k in 0..span.1 {
                    v.push(strings[span.0 + k].as_ptr());
                }
                v.push(std::ptr::null());
                lists.push(v);
            }
        }
        let lists: Box<[Vec<SANE_String_Const>]> = lists.into_boxed_slice();
        for d in &descs {
            if let Some(r) = d.range {
                ranges.push(r);
            }
        }
        let ranges: Box<[SANE_Range]> = ranges.into_boxed_slice();

        // 3. Build the descriptors, pointing at the finalized storage above.
        //    `ranges`/`lists` were filled by walking `descs` in order, so the
        //    walk counters below address the right entry without a lookup table.
        let descriptors: Box<[SANE_Option_Descriptor]> = {
            let mut li = 0usize;
            let mut ri = 0usize;
            descs
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let (constraint_type, constraint) = if slots[i].list.is_some() {
                        let p = lists[li].as_ptr();
                        li += 1;
                        (
                            SANE_CONSTRAINT_STRING_LIST,
                            SANE_Constraint { string_list: p },
                        )
                    } else if d.range.is_some() {
                        let p = &ranges[ri] as *const SANE_Range;
                        ri += 1;
                        (SANE_CONSTRAINT_RANGE, SANE_Constraint { range: p })
                    } else {
                        (
                            SANE_CONSTRAINT_NONE,
                            SANE_Constraint {
                                range: std::ptr::null(),
                            },
                        )
                    };
                    SANE_Option_Descriptor {
                        name: strings[slots[i].name].as_ptr(),
                        title: strings[slots[i].title].as_ptr(),
                        desc: strings[slots[i].desc].as_ptr(),
                        value_type: d.vtype,
                        unit: d.unit,
                        size: d.size,
                        cap: d.cap,
                        constraint_type,
                        constraint,
                    }
                })
                .collect()
        };

        let mut values = vec![
            Value::Button,                              // 0: group
            Value::Str(CString::new("Color").unwrap()), // 1: mode
            Value::Int(300),                            // 2: resolution
        ];
        if spec.has_adf {
            values.push(Value::Str(
                CString::new(if spec.has_duplex { "ADF Duplex" } else { "ADF" }).unwrap(),
            ));
        }
        for _ in 0..4 {
            values.push(Value::Fixed(0));
        }
        values.push(Value::Bool(0));
        values.push(Value::Button);

        Session {
            spec,
            values,
            descriptors,
            _strings: strings,
            _lists: lists,
            _ranges: ranges,
            started: false,
            cancelled: false,
            inexact: false,
            page: 0,
            params: None,
            line: 0,
            line_off: 0,
            reads: 0,
            disconnect_now: false,
        }
    }

    fn dpi(&self) -> i32 {
        match &self.values[2] {
            Value::Int(v) => *v,
            _ => 300,
        }
    }

    fn mode(&self) -> String {
        match &self.values[1] {
            Value::Str(s) => s.to_string_lossy().into_owned(),
            _ => "Color".into(),
        }
    }

    /// batch-scan follows the four geometry options.
    fn batch(&self) -> bool {
        let idx = if self.spec.has_adf { 8 } else { 7 };
        matches!(self.values.get(idx), Some(Value::Bool(1)))
    }

    fn descriptor_ptr(&self, option: SANE_Int) -> *const SANE_Option_Descriptor {
        match self.descriptors.get(option as usize) {
            Some(d) => d as *const _,
            None => std::ptr::null(),
        }
    }

    fn control(
        &mut self,
        option: SANE_Int,
        action: SANE_Action,
        value: *mut c_void,
        info: *mut SANE_Int,
    ) -> SANE_Status {
        self.inexact = false;
        // Copy out: `values` is mutated below while `d` is read. The pointers
        // inside stay valid (they address `_strings`/`_lists`/`_ranges`).
        let Some(d) = self.descriptors.get(option as usize).copied() else {
            return SANE_STATUS_INVAL;
        };
        let idx = option as usize;
        if !info.is_null() {
            unsafe { *info = 0 };
        }
        match action {
            SANE_ACTION_GET_VALUE => return self.get_into(idx, &d, value),
            SANE_ACTION_SET_AUTO => {
                return if d.cap & SANE_CAP_AUTOMATIC != 0 {
                    SANE_STATUS_GOOD
                } else {
                    SANE_STATUS_UNSUPPORTED
                }
            }
            _ => {}
        }
        let st = self.set_from(idx, &d, value);
        if st == SANE_STATUS_GOOD {
            if self.inexact && !info.is_null() {
                unsafe { *info |= SANE_INFO_INEXACT };
            }
            // Changing geometry or mode mid-frame forces the client to refetch
            // parameters, as a real backend would report.
            if self.started && (idx == 1 || idx == 2) && !info.is_null() {
                unsafe { *info |= SANE_INFO_RELOAD_PARAMS };
            }
        }
        st
    }

    fn get_into(&self, idx: usize, d: &SANE_Option_Descriptor, out: *mut c_void) -> SANE_Status {
        let Some(v) = self.values.get(idx) else {
            return SANE_STATUS_INVAL;
        };
        unsafe {
            match d.value_type {
                SANE_TYPE_INT | SANE_TYPE_BOOL => {
                    *(out as *mut SANE_Word) = match v {
                        Value::Int(i) => *i,
                        Value::Bool(b) => *b,
                        _ => 0,
                    }
                }
                SANE_TYPE_FIXED => {
                    *(out as *mut SANE_Fixed) = match v {
                        Value::Fixed(f) => *f,
                        Value::Int(i) => SANE_FIX(*i as f64),
                        _ => 0,
                    }
                }
                SANE_TYPE_STRING => {
                    let Value::Str(s) = v else {
                        return SANE_STATUS_INVAL;
                    };
                    let src = s.as_bytes_with_nul();
                    let n = src.len().min(d.size.max(0) as usize);
                    std::ptr::copy_nonoverlapping(src.as_ptr(), out as *mut u8, n);
                }
                _ => return SANE_STATUS_INVAL,
            }
        }
        SANE_STATUS_GOOD
    }

    fn set_from(
        &mut self,
        idx: usize,
        d: &SANE_Option_Descriptor,
        inp: *mut c_void,
    ) -> SANE_Status {
        if idx >= self.values.len() || !SANE_OPTION_IS_SETTABLE(d.cap) {
            return SANE_STATUS_INVAL;
        }
        unsafe {
            match d.value_type {
                SANE_TYPE_INT | SANE_TYPE_BOOL => {
                    let v = *(inp as *mut SANE_Word);
                    if d.constraint_type == SANE_CONSTRAINT_RANGE {
                        let r = *d.constraint.range;
                        if v < r.min || v > r.max {
                            return SANE_STATUS_INVAL;
                        }
                        if r.quant > 0 && v % r.quant != 0 {
                            // Backends snap to the quantum and report INEXACT.
                            self.values[idx] = Value::Int(v - v % r.quant);
                            self.inexact = true;
                            return SANE_STATUS_GOOD;
                        }
                    }
                    self.values[idx] = if d.value_type == SANE_TYPE_BOOL {
                        Value::Bool(v)
                    } else {
                        Value::Int(v)
                    };
                }
                SANE_TYPE_FIXED => self.values[idx] = Value::Fixed(*(inp as *mut SANE_Fixed)),
                SANE_TYPE_STRING => {
                    let s = CStr::from_ptr(inp as *const c_char);
                    if d.constraint_type == SANE_CONSTRAINT_STRING_LIST {
                        let list = d.constraint.string_list;
                        let mut k = 0;
                        let mut ok = false;
                        while !(*list.add(k)).is_null() {
                            if CStr::from_ptr(*list.add(k)) == s {
                                ok = true;
                                break;
                            }
                            k += 1;
                        }
                        if !ok {
                            return SANE_STATUS_INVAL;
                        }
                    }
                    self.values[idx] = Value::Str(s.to_owned());
                }
                SANE_TYPE_BUTTON => self.values[idx] = Value::Button,
                _ => return SANE_STATUS_UNSUPPORTED,
            }
        }
        SANE_STATUS_GOOD
    }

    fn start(&mut self) -> SANE_Status {
        let pages = if self.spec.has_adf && self.batch() {
            PAGE_COUNT
        } else {
            1
        };
        if self.page >= pages {
            self.started = false;
            return SANE_STATUS_NO_DOCS;
        }
        self.started = true;
        self.cancelled = false;
        self.params = Some(frame_for(self.dpi(), &self.mode()));
        self.line = 0;
        self.line_off = 0;
        SANE_STATUS_GOOD
    }

    fn read(&mut self, buf: &mut [u8], len: *mut SANE_Int) -> SANE_Status {
        self.reads += 1;
        if let Some(n) = env().disconnect_after {
            if self.reads > n {
                self.disconnect_now = true;
                return SANE_STATUS_IO_ERROR;
            }
        }
        if self.cancelled {
            return SANE_STATUS_CANCELLED;
        }
        let Some(p) = self.params else {
            unsafe { *len = 0 };
            return SANE_STATUS_EOF;
        };
        if self.line >= p.lines {
            self.page += 1;
            self.started = false;
            self.params = None;
            unsafe { *len = 0 };
            return SANE_STATUS_EOF;
        }
        let channels = if p.format == SANE_FRAME_GRAY { 1 } else { 3 };
        let bpl = p.bytes_per_line as usize;
        let out = buf.len().min(bpl - self.line_off);
        for (i, byte) in buf[..out].iter_mut().enumerate() {
            let col = self.line_off + i;
            *byte = match channels {
                1 => (self.line as usize + col) as u8,
                _ => match col % 3 {
                    0 => self.line as u8,
                    1 => col as u8,
                    _ => 255 - col as u8,
                },
            };
        }
        self.line_off += out;
        if self.line_off >= bpl {
            self.line += 1;
            self.line_off = 0;
        }
        unsafe { *len = out as SANE_Int };
        SANE_STATUS_GOOD
    }
}

// ---------------------------------------------------------------------------
// registry
// ---------------------------------------------------------------------------

struct Registry {
    sessions: Vec<Option<Session>>,
    busy: Vec<bool>,
    disconnected: Vec<String>,
    list_cache: Vec<*const SANE_Device>,
}

impl Registry {
    fn new() -> Self {
        Registry {
            sessions: Vec::new(),
            busy: vec![false; DEVICES.len()],
            disconnected: Vec::new(),
            list_cache: Vec::new(),
        }
    }

    fn is_disconnected(&self, name: &str) -> bool {
        self.disconnected.iter().any(|d| d == name)
    }

    /// Returns a NULL-terminated array, valid until the next call — exactly the
    /// lifetime `sane_get_devices` guarantees.
    fn device_array(&mut self) -> *const *const SANE_Device {
        let ds = device_structs();
        self.list_cache = ds
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.is_disconnected(DEVICES[*i].name))
            .map(|(_, d)| d as *const SANE_Device)
            .collect();
        self.list_cache.push(std::ptr::null());
        self.list_cache.as_ptr()
    }

    fn find_slot(&self, want: &str) -> Option<usize> {
        DEVICES
            .iter()
            .position(|d| d.name == want || want.ends_with(d.model))
    }
}

static REG: OnceLock<Mutex<Registry>> = OnceLock::new();

// SAFETY: raw pointers in Registry address leaked, process-lifetime static data
// (`device_structs`) or Session storage finalized before the pointers are taken.
// The Mutex serializes every access.
unsafe impl Send for Registry {}
unsafe impl Sync for Registry {}

fn reg<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let m = REG.get_or_init(|| Mutex::new(Registry::new()));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

/// SANE handles are opaque, always non-null pointers. The stub encodes its
/// slot as index + 1 so a null handle means "not open", exactly as a real backend
/// does, which lets callers keep null as their closed marker.
fn slot(device: SANE_Handle) -> Option<usize> {
    (!device.0.is_null()).then(|| device.0 as usize - 1)
}

fn mark_disconnected(name: &str) {
    reg(|r| {
        if !r.is_disconnected(name) {
            r.disconnected.push(name.to_string());
        }
    });
}

// ---------------------------------------------------------------------------
// the ops table
// ---------------------------------------------------------------------------

unsafe extern "C" fn stub_init(vc: *mut SANE_Int, _authorize: *const c_void) -> SANE_Status {
    let _ = env();
    if !vc.is_null() {
        unsafe { *vc = version_code(1, 3, 1) };
    }
    SANE_STATUS_GOOD
}

unsafe extern "C" fn stub_exit() {}

unsafe extern "C" fn stub_get_devices(
    list: *mut *const *const SANE_Device,
    _local: SANE_Bool,
) -> SANE_Status {
    if list.is_null() {
        return SANE_STATUS_INVAL;
    }
    unsafe { *list = reg(|r| r.device_array()) };
    SANE_STATUS_GOOD
}

unsafe extern "C" fn stub_open(name: *const c_char, device: *mut SANE_Handle) -> SANE_Status {
    if name.is_null() || device.is_null() {
        return SANE_STATUS_INVAL;
    }
    let want = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    // Asked for while the device is being handed back: the answer is the I/O error the
    // real backend gives, before any of the bookkeeping below, because nothing was
    // opened and nothing has to be closed.
    if env().refuse_open.map_or(false, |until| epoch_ms() < until) {
        return SANE_STATUS_IO_ERROR;
    }
    reg(|r| {
        // sane.h: INVAL "includes no dev at open".
        let Some(i) = r.find_slot(&want) else {
            return SANE_STATUS_INVAL;
        };
        if r.is_disconnected(DEVICES[i].name) {
            return SANE_STATUS_INVAL;
        }
        if r.busy[i] {
            return SANE_STATUS_DEVICE_BUSY;
        }
        r.busy[i] = true;
        r.sessions.push(Some(Session::new(DEVICES[i])));
        unsafe { *device = SANE_Handle(r.sessions.len() as *mut c_void) };
        SANE_STATUS_GOOD
    })
}

unsafe extern "C" fn stub_close(device: SANE_Handle) {
    if env().deaf {
        // The half that matters for the kill policy: a backend deaf to a cancel is
        // deaf while closing too, so the child is inside the backend when the daemon
        // has already stopped waiting for it. Bounded, because a fake that never
        // returns would leave a process behind after its test.
        std::thread::sleep(std::time::Duration::from_secs(20));
    }
    reg(|r| {
        if let Some(Some(s)) = slot(device).and_then(|i| r.sessions.get(i)) {
            if let Some(i) = DEVICES.iter().position(|d| d.name == s.spec.name) {
                r.busy[i] = false;
            }
        }
        if let Some(entry) = slot(device).and_then(|i| r.sessions.get_mut(i)) {
            *entry = None;
        }
    });
}

unsafe extern "C" fn stub_get_option_descriptor(
    device: SANE_Handle,
    option: SANE_Int,
) -> *const SANE_Option_Descriptor {
    reg(|r| match slot(device).and_then(|i| r.sessions.get(i)) {
        Some(Some(s)) => s.descriptor_ptr(option),
        _ => std::ptr::null(),
    })
}

unsafe extern "C" fn stub_control_option(
    device: SANE_Handle,
    option: SANE_Int,
    action: SANE_Action,
    value: *mut c_void,
    info: *mut SANE_Int,
) -> SANE_Status {
    if value.is_null() {
        return SANE_STATUS_INVAL;
    }
    reg(|r| match slot(device).and_then(|i| r.sessions.get_mut(i)) {
        Some(Some(s)) => s.control(option, action, value, info),
        _ => SANE_STATUS_INVAL,
    })
}

unsafe extern "C" fn stub_get_parameters(
    device: SANE_Handle,
    params: *mut SANE_Parameters,
) -> SANE_Status {
    if params.is_null() {
        return SANE_STATUS_INVAL;
    }
    reg(|r| match slot(device).and_then(|i| r.sessions.get(i)) {
        Some(Some(s)) => match s.params {
            Some(p) => {
                unsafe { *params = p };
                SANE_STATUS_GOOD
            }
            None => SANE_STATUS_INVAL,
        },
        _ => SANE_STATUS_INVAL,
    })
}

unsafe extern "C" fn stub_start(device: SANE_Handle) -> SANE_Status {
    reg(|r| match slot(device).and_then(|i| r.sessions.get_mut(i)) {
        Some(Some(s)) => s.start(),
        _ => SANE_STATUS_INVAL,
    })
}

unsafe extern "C" fn stub_read(
    device: SANE_Handle,
    data: *mut SANE_Byte,
    max_length: SANE_Int,
    len: *mut SANE_Int,
) -> SANE_Status {
    if data.is_null() || len.is_null() {
        return SANE_STATUS_INVAL;
    }
    if env().hang || env().deaf {
        // A backend that only unblocks once `sane_cancel` arrives, which is why
        // the daemon must be able to cancel from another thread. `STUB_DEAF` is the
        // same read with the cancel ignored: the point of it is a thread that is
        // still inside the backend when the daemon has already given up on it. Both
        // bounded so a missed cancel fails a test instead of hanging it — the deaf
        // one far past any test's patience, because its whole meaning is that
        // nothing the daemon does shortens it.
        let deaf = env().deaf;
        let wait = if deaf { 30 } else { 5 };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
        while std::time::Instant::now() < deadline {
            let cancelled = !deaf
                && reg(|r| match slot(device).and_then(|i| r.sessions.get(i)) {
                    Some(Some(s)) => s.cancelled,
                    _ => false,
                });
            if cancelled {
                return SANE_STATUS_CANCELLED;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        return SANE_STATUS_IO_ERROR;
    }
    let buf = unsafe { std::slice::from_raw_parts_mut(data, max_length.max(0) as usize) };
    let (st, disconnect, name) = reg(|r| match slot(device).and_then(|i| r.sessions.get_mut(i)) {
        Some(Some(s)) => (s.read(buf, len), s.disconnect_now, s.spec.name),
        _ => (SANE_STATUS_INVAL, false, ""),
    });
    if disconnect {
        mark_disconnected(name);
    }
    st
}

unsafe extern "C" fn stub_cancel(device: SANE_Handle) {
    // Legal from another thread while sane_read blocks, per the SANE API.
    reg(|r| {
        if let Some(Some(s)) = slot(device).and_then(|i| r.sessions.get_mut(i)) {
            s.cancelled = true;
        }
    });
}

unsafe extern "C" fn stub_strstatus(status: SANE_Status) -> *const c_char {
    static CACHE: OnceLock<Vec<CString>> = OnceLock::new();
    let v = CACHE.get_or_init(|| {
        (0..16)
            .map(|i| CString::new(status_str(i)).unwrap())
            .collect()
    });
    match v.get(status as usize) {
        Some(s) => s.as_ptr(),
        None => std::ptr::null(),
    }
}

pub static OPS: SaneOps = SaneOps {
    init: stub_init,
    exit: stub_exit,
    get_devices: stub_get_devices,
    open: stub_open,
    close: stub_close,
    get_option_descriptor: stub_get_option_descriptor,
    control_option: stub_control_option,
    get_parameters: stub_get_parameters,
    start: stub_start,
    read: stub_read,
    cancel: stub_cancel,
    strstatus: stub_strstatus,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::MaybeUninit;
    use std::ptr::null_mut;

    /// The fake backend models one session per device (DEVICE_BUSY), so its own
    /// tests must not open the same device concurrently.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn open_lock() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn descriptors_use_the_real_layout() {
        let _serial = open_lock();
        let mut h = SANE_Handle(null_mut());
        unsafe {
            assert_eq!(stub_open(c"stub:adf".as_ptr(), &mut h), SANE_STATUS_GOOD);
            let mode = stub_get_option_descriptor(h, 1);
            assert!(!mode.is_null());
            assert_eq!((*mode).value_type, SANE_TYPE_STRING);
            assert_eq!((*mode).constraint_type, SANE_CONSTRAINT_STRING_LIST);
            assert_eq!(CStr::from_ptr((*mode).name).to_bytes(), b"mode");
            assert_eq!(CStr::from_ptr((*mode).title).to_bytes(), b"Scan Mode");
            // String lists are NULL-terminated arrays of char*.
            let list = (*mode).constraint.string_list;
            assert_eq!(CStr::from_ptr(*list).to_bytes(), b"Lineart");
            assert_eq!(CStr::from_ptr(*list.add(2)).to_bytes(), b"Color");
            assert!((*list.add(3)).is_null());

            let res = stub_get_option_descriptor(h, 2);
            assert_eq!((*res).value_type, SANE_TYPE_INT);
            assert_eq!((*res).unit, SANE_UNIT_DPI);
            assert_eq!((*(*res).constraint.range).max, 1200);
            stub_close(h);
        }
    }

    #[test]
    fn frame_and_read_loop() {
        let _serial = open_lock();
        let mut h = SANE_Handle(null_mut());
        let mut p = MaybeUninit::<SANE_Parameters>::zeroed();
        unsafe {
            assert_eq!(stub_open(c"stub:flat".as_ptr(), &mut h), SANE_STATUS_GOOD);
            assert_eq!(stub_start(h), SANE_STATUS_GOOD);
            assert_eq!(stub_get_parameters(h, p.as_mut_ptr()), SANE_STATUS_GOOD);
            let p = p.assume_init();
            assert_eq!((p.pixels_per_line, p.lines, p.depth), (300, 300, 8));
            assert_eq!(p.format, SANE_FRAME_RGB);
            assert_eq!(p.bytes_per_line, 900);

            let mut buf = [0u8; 4096];
            let mut total = 0usize;
            loop {
                let mut len = 0;
                let st = stub_read(h, buf.as_mut_ptr(), buf.len() as i32, &mut len);
                if st == SANE_STATUS_EOF {
                    break;
                }
                assert_eq!(st, SANE_STATUS_GOOD);
                total += len as usize;
            }
            assert_eq!(total, (p.bytes_per_line * p.lines) as usize);
            stub_close(h);
        }
    }

    #[test]
    fn busy_then_released() {
        let _serial = open_lock();
        let mut h = SANE_Handle(null_mut());
        let mut h2 = SANE_Handle(null_mut());
        unsafe {
            assert_eq!(stub_open(c"stub:flat".as_ptr(), &mut h), SANE_STATUS_GOOD);
            assert_eq!(
                stub_open(c"stub:flat".as_ptr(), &mut h2),
                SANE_STATUS_DEVICE_BUSY
            );
            stub_close(h);
            assert_eq!(stub_open(c"stub:flat".as_ptr(), &mut h2), SANE_STATUS_GOOD);
            stub_close(h2);
        }
    }

    #[test]
    fn range_and_string_list_are_enforced() {
        let _serial = open_lock();
        let mut h = SANE_Handle(null_mut());
        unsafe {
            assert_eq!(stub_open(c"stub:adf".as_ptr(), &mut h), SANE_STATUS_GOOD);
            let mut info = 0;
            let mut too_big: SANE_Word = 2000;
            assert_eq!(
                stub_control_option(
                    h,
                    2,
                    SANE_ACTION_SET_VALUE,
                    &mut too_big as *mut _ as *mut c_void,
                    &mut info
                ),
                SANE_STATUS_INVAL
            );
            // 310 dpi with quant 50 snaps down to 300 and reports INEXACT.
            let mut off_quant: SANE_Word = 310;
            assert_eq!(
                stub_control_option(
                    h,
                    2,
                    SANE_ACTION_SET_VALUE,
                    &mut off_quant as *mut _ as *mut c_void,
                    &mut info
                ),
                SANE_STATUS_GOOD
            );
            assert_ne!(info & SANE_INFO_INEXACT, 0);
            let mut back: SANE_Word = 0;
            assert_eq!(
                stub_control_option(
                    h,
                    2,
                    SANE_ACTION_GET_VALUE,
                    &mut back as *mut _ as *mut c_void,
                    &mut info
                ),
                SANE_STATUS_GOOD
            );
            assert_eq!(back, 300);

            let bad = CString::new("CMYK").unwrap();
            let mut buf = [0u8; 32];
            buf[..bad.as_bytes_with_nul().len()].copy_from_slice(bad.as_bytes_with_nul());
            assert_eq!(
                stub_control_option(
                    h,
                    1,
                    SANE_ACTION_SET_VALUE,
                    buf.as_mut_ptr() as *mut c_void,
                    &mut info
                ),
                SANE_STATUS_INVAL
            );
            stub_close(h);
        }
    }
}
