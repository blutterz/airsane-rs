//! Safe view of a single open SANE device.
//!
//! [`Device`] owns a `SANE_Handle` and is `!Send` because the handle wraps a
//! raw pointer, which is the whole point: see the crate docs. It is only ever
//! constructed, used and dropped inside its worker thread.

use crate::worker::{SaneError, Shared};
use crate::{as_string, init};
use airsane_sys::*;
use std::ffi::c_void;
use std::sync::Arc;

/// What kind of value an option holds (`SANE_ValueType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Fixed,
    Str,
    Button,
    Group,
    /// A value type this build does not know; kept so the option still shows up.
    Unknown,
}

impl Kind {
    fn from_raw(v: SANE_ValueType) -> Kind {
        match v {
            SANE_TYPE_BOOL => Kind::Bool,
            SANE_TYPE_INT => Kind::Int,
            SANE_TYPE_FIXED => Kind::Fixed,
            SANE_TYPE_STRING => Kind::Str,
            SANE_TYPE_BUTTON => Kind::Button,
            SANE_TYPE_GROUP => Kind::Group,
            _ => Kind::Unknown,
        }
    }
}

/// Physical unit an option's value is expressed in (`SANE_Unit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    None,
    Pixel,
    Bit,
    Mm,
    Dpi,
    Percent,
    Microsecond,
    Unknown,
}

impl Unit {
    fn from_raw(v: SANE_Unit) -> Unit {
        match v {
            SANE_UNIT_NONE => Unit::None,
            SANE_UNIT_PIXEL => Unit::Pixel,
            SANE_UNIT_BIT => Unit::Bit,
            SANE_UNIT_MM => Unit::Mm,
            SANE_UNIT_DPI => Unit::Dpi,
            SANE_UNIT_PERCENT => Unit::Percent,
            SANE_UNIT_MICROSECOND => Unit::Microsecond,
            _ => Unit::Unknown,
        }
    }

    pub fn suffix(&self) -> &'static str {
        match self {
            Unit::Mm => "mm",
            Unit::Dpi => "dpi",
            Unit::Pixel => "pixel",
            Unit::Bit => "bit",
            Unit::Percent => "%",
            Unit::Microsecond => "µs",
            _ => "",
        }
    }
}

/// Allowed values for an option (`SANE_Constraint_Type`).
#[derive(Debug, Clone, PartialEq)]
pub enum Constraint {
    None,
    /// `min..max` in steps of `quant` (absent when the backend reports 0).
    /// Already converted to natural units, so `Fixed` bounds are plain floats.
    Range {
        min: Value,
        max: Value,
        quant: Option<Value>,
    },
    Values(Vec<Value>),
    Strings(Vec<String>),
}

/// An option's value, decoded from the backend's wire format.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i32),
    /// Already unscaled from 16.16 fixed point.
    Fixed(f64),
    Str(String),
    /// Press-only option; reading it yields this.
    Button,
    Group,
    /// An option whose type we could not decode, kept as raw bytes.
    Raw(Vec<u8>),
}

impl Value {
    /// Numeric view for range checks and XML output.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::Fixed(v) => Some(*v),
            Value::Bool(v) => Some(if *v { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    /// How the value should appear in `--dump-options` / eSCL XML.
    pub fn display(&self) -> String {
        match self {
            Value::Bool(v) => v.to_string(),
            Value::Int(v) => v.to_string(),
            Value::Fixed(v) => fmt_fixed(*v),
            Value::Str(v) => v.clone(),
            Value::Button => "(button)".into(),
            Value::Group => "(group)".into(),
            Value::Raw(b) => format!("{} bytes", b.len()),
        }
    }

    fn kind(&self) -> Kind {
        match self {
            Value::Bool(_) => Kind::Bool,
            Value::Int(_) => Kind::Int,
            Value::Fixed(_) => Kind::Fixed,
            Value::Str(_) => Kind::Str,
            Value::Button => Kind::Button,
            Value::Group => Kind::Group,
            Value::Raw(_) => Kind::Unknown,
        }
    }
}

/// Print a fixed-point value without a spurious `.0` on whole numbers but
/// keeping precision for e.g. 1.5 mm margins.
pub fn fmt_fixed(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.3}")
    }
}

/// One entry of the backend's option list.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionDescriptor {
    pub index: SANE_Int,
    pub name: String,
    pub title: String,
    pub desc: String,
    pub kind: Kind,
    pub unit: Unit,
    /// Byte size the backend expects, or -1 when variable.
    pub size: SANE_Int,
    pub cap: SANE_Int,
    pub constraint: Constraint,
}

impl OptionDescriptor {
    pub fn active(&self) -> bool {
        SANE_OPTION_IS_ACTIVE(self.cap)
    }
    pub fn settable(&self) -> bool {
        SANE_OPTION_IS_SETTABLE(self.cap)
    }
    pub fn read_only(&self) -> bool {
        SANE_OPTION_IS_READONLY(self.cap)
    }

    /// Backend descriptors are static strings; copy them out before the handle
    /// is used for anything else.
    fn from_raw(index: SANE_Int, d: &SANE_Option_Descriptor) -> OptionDescriptor {
        let kind = Kind::from_raw(d.value_type);
        let constraint = match d.constraint_type {
            // Each union member is a pointer to backend-owned data; `as_ref`
            // on the field (not on a deref of it) is what yields a borrow.
            SANE_CONSTRAINT_RANGE => unsafe { d.constraint.range.as_ref() }
                .map(|r| Constraint::Range {
                    min: num(kind, r.min),
                    max: num(kind, r.max),
                    quant: (r.quant != 0).then(|| num(kind, r.quant)),
                })
                .unwrap_or(Constraint::None),
            SANE_CONSTRAINT_WORD_LIST => {
                let list = unsafe { d.constraint.word_list };
                if list.is_null() {
                    Constraint::None
                } else {
                    // word_list[0] is the count, followed by that many values.
                    let n = unsafe { *list }.max(0) as usize;
                    let words = unsafe { std::slice::from_raw_parts(list.add(1), n) };
                    Constraint::Values(words.iter().map(|&w| num(kind, w)).collect())
                }
            }
            SANE_CONSTRAINT_STRING_LIST => {
                let list = unsafe { d.constraint.string_list };
                if list.is_null() {
                    Constraint::None
                } else {
                    let mut strings = Vec::new();
                    for i in 0..MAX_OPTIONS as usize {
                        let p = unsafe { *list.add(i) };
                        if p.is_null() {
                            break;
                        }
                        strings.push(as_string(p));
                    }
                    Constraint::Strings(strings)
                }
            }
            _ => Constraint::None,
        };
        OptionDescriptor {
            index,
            name: as_string(d.name),
            title: as_string(d.title),
            desc: as_string(d.desc),
            kind,
            unit: Unit::from_raw(d.unit),
            size: d.size,
            cap: d.cap,
            constraint,
        }
    }
}

fn num(kind: Kind, w: SANE_Word) -> Value {
    match kind {
        Kind::Fixed => Value::Fixed(SANE_UNFIX(w)),
        _ => Value::Int(w),
    }
}

/// A page of image data plus the status that produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame(pub SANE_Frame);

impl Frame {
    pub fn from_raw(f: SANE_Frame) -> Frame {
        Frame(f)
    }
    pub fn channels(&self) -> usize {
        match self.0 {
            SANE_FRAME_RGB => 3,
            SANE_FRAME_RED | SANE_FRAME_GREEN | SANE_FRAME_BLUE => 1,
            _ => 1,
        }
    }
    pub fn is_gray(&self) -> bool {
        self.0 == SANE_FRAME_GRAY
    }
    pub fn is_rgb(&self) -> bool {
        self.0 == SANE_FRAME_RGB
    }
    pub fn text(&self) -> &'static str {
        match self.0 {
            SANE_FRAME_GRAY => "gray",
            SANE_FRAME_RGB => "rgb",
            SANE_FRAME_RED => "red",
            SANE_FRAME_GREEN => "green",
            SANE_FRAME_BLUE => "blue",
            _ => "unknown",
        }
    }
}

/// An open scanner. Kept on one thread for its whole life.
pub struct Device {
    name: String,
    /// Holds the `sane_init` reference for as long as the handle is open.
    _init: crate::InitGuard,
    handle: SANE_Handle,
    shared: Arc<Shared>,
    options: Vec<OptionDescriptor>,
}

impl Device {
    /// `sane_open` + first option read. Must run on the thread that will own
    /// the device; [`crate::SaneWorker`] guarantees that.
    pub(crate) fn open(name: &str, shared: Arc<Shared>) -> Result<Device, SaneError> {
        if ops().is_none() {
            return Err(SaneError::NoBackend);
        }
        let _init = init().map_err(SaneError::from_status)?;
        let cname = std::ffi::CString::new(name)
            .map_err(|_| SaneError::BadValue(format!("device name {name:?} contains a NUL")))?;
        let ops = ops().ok_or(SaneError::NoBackend)?;
        let mut handle = SANE_Handle(std::ptr::null_mut());
        let status = unsafe { (ops.open)(cname.as_ptr(), &mut handle) };
        if status != SANE_STATUS_GOOD {
            return Err(SaneError::from_status(status));
        }
        // Publish before the first control_option so a cancel arriving during
        // option setup still reaches the backend.
        shared.set_handle(handle);
        let mut dev = Device {
            name: name.to_string(),
            _init,
            handle,
            shared,
            options: Vec::new(),
        };
        dev.load_options();
        Ok(dev)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn options(&self) -> &[OptionDescriptor] {
        &self.options
    }

    pub fn option(&self, name: &str) -> Option<&OptionDescriptor> {
        self.options.iter().find(|o| o.name == name)
    }

    /// `sane_get_parameters`. Errors until [`start`](Self::start) succeeds,
    /// which is what SANE says it does.
    pub fn parameters(&self) -> Result<SANE_Parameters, SaneError> {
        let ops = ops().ok_or(SaneError::NoBackend)?;
        let mut p = SANE_Parameters {
            format: 0,
            last_frame: 0,
            bytes_per_line: 0,
            pixels_per_line: 0,
            lines: 0,
            depth: 0,
        };
        let status = unsafe { (ops.get_parameters)(self.handle, &mut p) };
        if status != SANE_STATUS_GOOD {
            return Err(SaneError::from_status(status));
        }
        Ok(p)
    }

    pub fn start(&mut self) -> Result<SANE_Parameters, SaneError> {
        let ops = ops().ok_or(SaneError::NoBackend)?;
        let status = unsafe { (ops.start)(self.handle) };
        if status != SANE_STATUS_GOOD {
            return Err(SaneError::from_status(status));
        }
        self.parameters()
    }

    /// Pull up to `want` bytes. `Ok((data, status))` with status `GOOD` (more
    /// to come) or `EOF` (this frame finished); every other status, including
    /// the paper-path ones, is an error so a caller cannot mistake a jam for
    /// the end of a page.
    pub fn read(&mut self, want: usize) -> Result<(Vec<SANE_Byte>, SANE_Status), SaneError> {
        let ops = ops().ok_or(SaneError::NoBackend)?;
        let mut buf = vec![0u8; want];
        let mut len: SANE_Int = 0;
        let status =
            unsafe { (ops.read)(self.handle, buf.as_mut_ptr(), want as SANE_Int, &mut len) };
        match status {
            SANE_STATUS_GOOD | SANE_STATUS_EOF => {}
            _ => return Err(SaneError::from_status(status)),
        }
        let n = (len.max(0) as usize).min(buf.len());
        buf.truncate(n);
        Ok((buf, status))
    }

    pub fn get(&self, name: &str) -> Result<Value, SaneError> {
        let d = self
            .option(name)
            .ok_or_else(|| SaneError::UnknownOption(name.to_string()))?
            .clone();
        let ops = ops().ok_or(SaneError::NoBackend)?;
        let size = buffer_size(&d)?;
        let mut raw = vec![0u8; size];
        let mut info: SANE_Int = 0;
        let status = unsafe {
            (ops.control_option)(
                self.handle,
                d.index,
                SANE_ACTION_GET_VALUE,
                raw.as_mut_ptr() as *mut c_void,
                &mut info,
            )
        };
        if status != SANE_STATUS_GOOD {
            return Err(SaneError::from_status(status));
        }
        Ok(decode(&d, &raw))
    }

    /// `sane_control_option(SET_VALUE)`, answered with the `SANE_Info` word. A
    /// value whose kind does not match the descriptor is rejected here rather
    /// than written as garbage.
    ///
    /// The word is returned because it is the only notice a caller gets that the
    /// geometry changed under it, and asking again would race whatever arrived in
    /// between. The descriptors themselves are reloaded here: the index map this
    /// object caches is stale the moment the backend says so.
    pub fn set(&mut self, name: &str, value: Value) -> Result<SANE_Int, SaneError> {
        let d = self
            .option(name)
            .ok_or_else(|| SaneError::UnknownOption(name.to_string()))?
            .clone();
        if !d.settable() {
            return Err(SaneError::BadValue(format!(
                "option {} is not settable",
                d.name
            )));
        }
        let ops = ops().ok_or(SaneError::NoBackend)?;
        let mut raw = encode(&d, &value)?;
        let mut info: SANE_Int = 0;
        let status = unsafe {
            (ops.control_option)(
                self.handle,
                d.index,
                SANE_ACTION_SET_VALUE,
                raw.as_mut_ptr() as *mut c_void,
                &mut info,
            )
        };
        if status != SANE_STATUS_GOOD {
            return Err(SaneError::from_status(status));
        }
        // Changing geometry/mode invalidates everything cached downstream.
        if info & SANE_INFO_RELOAD_OPTIONS != 0 {
            self.load_options();
        }
        Ok(info)
    }

    /// Fire a button option (e.g. `test-page`, or `--include-buttons`).
    pub fn button(&mut self, name: &str) -> Result<(), SaneError> {
        let d = self
            .option(name)
            .ok_or_else(|| SaneError::UnknownOption(name.to_string()))?
            .clone();
        if d.kind != Kind::Button {
            return Err(SaneError::BadValue(format!("{} is not a button", d.name)));
        }
        let ops = ops().ok_or(SaneError::NoBackend)?;
        let mut value: SANE_Word = 0;
        let status = unsafe {
            (ops.control_option)(
                self.handle,
                d.index,
                SANE_ACTION_SET_VALUE,
                &mut value as *mut _ as *mut c_void,
                std::ptr::null_mut(),
            )
        };
        if status != SANE_STATUS_GOOD {
            return Err(SaneError::from_status(status));
        }
        Ok(())
    }

    /// Reload the option list after `SANE_INFO_RELOAD_OPTIONS`.
    fn load_options(&mut self) {
        self.options.clear();
        let Some(ops) = ops() else { return };
        let mut index: SANE_Int = 0;
        loop {
            let p = unsafe { (ops.get_option_descriptor)(self.handle, index) };
            if p.is_null() {
                break;
            }
            // Bound the walk: a misbehaving backend that never returns NULL
            // must not spin here forever holding the device.
            if index > MAX_OPTIONS {
                break;
            }
            self.options
                .push(unsafe { OptionDescriptor::from_raw(index, &*p) });
            index += 1;
        }
    }
}

/// Human-readable option table, in the order the backend lists them.
///
/// Free rather than a method because the same text is wanted from the other side
/// of the process boundary, where only the descriptors travelled and every value
/// has to be asked for by name: `current` is that question.
pub fn help_text<F>(name: &str, options: &[OptionDescriptor], mut current: F) -> String
where
    F: FnMut(&str) -> String,
{
    let mut out = String::new();
    out.push_str(&format!("Options for device \"{name}\":\n\n"));
    for d in options {
        let flags = describe_caps(d.cap);
        out.push_str(&format!("  {} [{}] {}\n", d.name, kind_str(d.kind), flags));
        if !d.title.is_empty() {
            out.push_str(&format!("      {}\n", d.title));
        }
        if !d.desc.is_empty() {
            for line in d.desc.lines() {
                out.push_str(&format!("      {line}\n"));
            }
        }
        let unit = d.unit.suffix();
        match &d.constraint {
            Constraint::None => {}
            Constraint::Range { min, max, quant } => {
                let q = match quant {
                    Some(q) => format!(" in steps of {}", q.display()),
                    None => String::new(),
                };
                out.push_str(&format!(
                    "      Type: {}, Range: {} to {}{}.\n",
                    kind_str(d.kind),
                    min.display(),
                    max.display(),
                    q
                ));
            }
            Constraint::Values(vs) => out.push_str(&format!(
                "      Type: {}, Allowed values: {}.\n",
                kind_str(d.kind),
                vs.iter()
                    .map(|v| v.display())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Constraint::Strings(ss) => out.push_str(&format!(
                "      Type: String, Allowed values: {}.\n",
                ss.join(", ")
            )),
        }
        if !unit.is_empty() {
            out.push_str(&format!("      Unit: {unit}.\n"));
        }
        // Groups and buttons carry no value; asking the backend for one is
        // noise, and for a zero-size group it cannot work.
        if matches!(d.kind, Kind::Bool | Kind::Int | Kind::Fixed | Kind::Str) {
            out.push_str(&format!("      Current setting: {}.\n", current(&d.name)));
        }
        out.push('\n');
    }
    out
}

impl Device {
    /// This device's option table, with its current values.
    pub fn help(&self) -> String {
        help_text(&self.name, &self.options, |name| match self.get(name) {
            Ok(v) => v.display(),
            Err(e) => format!("<{e}>"),
        })
    }

    /// `sane_close`, once. Called by the worker thread; `Drop` covers the
    /// panic path so a crashed job cannot leak the handle.
    pub(crate) fn close(&mut self) {
        if self.handle.0.is_null() {
            return;
        }
        // Order matters: taking the cancel lock and clearing the published
        // pointer before `sane_close` is what makes a concurrent
        // `request_cancel` either run against a live handle or see nothing.
        let _guard = self.shared.lock_cancel();
        self.shared.clear_handle();
        if let Some(ops) = ops() {
            unsafe { (ops.close)(self.handle) };
        }
        self.handle = SANE_Handle(std::ptr::null_mut());
        drop(_guard);
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.close();
    }
}

const MAX_OPTIONS: SANE_Int = 4096;

fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::Bool => "Boolean",
        Kind::Int => "Integer",
        Kind::Fixed => "Fixed",
        Kind::Str => "String",
        Kind::Button => "Button",
        Kind::Group => "Group",
        Kind::Unknown => "Unknown",
    }
}

fn describe_caps(cap: SANE_Int) -> String {
    let mut parts = Vec::new();
    if cap & SANE_CAP_SOFT_SELECT != 0 {
        parts.push("soft-select");
    }
    if cap & SANE_CAP_HARD_SELECT != 0 {
        parts.push("hard-select");
    }
    if cap & SANE_CAP_SOFT_DETECT != 0 {
        parts.push("soft-detect");
    }
    if cap & SANE_CAP_EMULATED != 0 {
        parts.push("emulated");
    }
    if cap & SANE_CAP_AUTOMATIC != 0 {
        parts.push("automatic");
    }
    if cap & SANE_CAP_INACTIVE != 0 {
        parts.push("inactive");
    }
    if cap & SANE_CAP_ADVANCED != 0 {
        parts.push("advanced");
    }
    if parts.is_empty() {
        "(none)".to_string()
    } else {
        parts.join(", ")
    }
}

/// Bytes to reserve for an option's value.
fn buffer_size(d: &OptionDescriptor) -> Result<usize, SaneError> {
    if d.size < 0 {
        // Variable-length strings are read with a generous scratch buffer;
        // sane_control_option truncates rather than overflow.
        return Ok(MAX_VARIABLE_STRING);
    }
    if d.size == 0 {
        return Err(SaneError::BadValue(format!(
            "option {} reports zero size",
            d.name
        )));
    }
    Ok(d.size as usize)
}

const MAX_VARIABLE_STRING: usize = 4096;

fn decode(d: &OptionDescriptor, raw: &[u8]) -> Value {
    // Backends use 1, 2 or 4-byte words; pad so a short value cannot panic.
    let word = |b: &[u8]| -> i32 {
        let mut buf = [0u8; 4];
        let n = b.len().min(4);
        buf[..n].copy_from_slice(&b[..n]);
        match b.len() {
            1 => buf[0] as i8 as i32,
            2 => i16::from_ne_bytes([buf[0], buf[1]]) as i32,
            _ => i32::from_ne_bytes(buf),
        }
    };
    match d.kind {
        Kind::Bool => Value::Bool(word(raw) != 0),
        Kind::Int => Value::Int(word(raw)),
        Kind::Fixed => Value::Fixed(SANE_UNFIX(word(raw))),
        Kind::Str => {
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            Value::Str(String::from_utf8_lossy(&raw[..end]).into_owned())
        }
        Kind::Button => Value::Button,
        Kind::Group => Value::Group,
        Kind::Unknown => Value::Raw(raw.to_vec()),
    }
}

fn encode(d: &OptionDescriptor, value: &Value) -> Result<Vec<u8>, SaneError> {
    // A button is fired through Device::button; setting one by value is a
    // caller mistake worth reporting instead of silently ignoring.
    let size = buffer_size(d)?;
    let mut out = vec![0u8; size];
    let put_word = |v: SANE_Word, out: &mut Vec<u8>| {
        // Sizes are 1/2/4 in practice; writing the low-order bytes matches the
        // little-endian targets we run on (x86_64, aarch64).
        let bytes = v.to_ne_bytes();
        let n = out.len().min(bytes.len());
        out[..n].copy_from_slice(&bytes[..n]);
    };
    match (d.kind, value) {
        (Kind::Bool, Value::Bool(v)) => put_word(if *v { SANE_TRUE } else { SANE_FALSE }, &mut out),
        (Kind::Int, Value::Int(v)) => put_word(*v, &mut out),
        (Kind::Fixed, Value::Fixed(v)) => put_word(SANE_FIX(*v), &mut out),
        // Backends that declare INT but are fed a FIXED-looking value, and the
        // other way round, are accepted: scanimage-style callers pass doubles.
        (Kind::Int, Value::Fixed(v)) => put_word(*v as SANE_Word, &mut out),
        (Kind::Fixed, Value::Int(v)) => put_word(SANE_FIX(*v as f64), &mut out),
        (Kind::Str, Value::Str(s)) => {
            let bytes = s.as_bytes();
            let n = bytes.len().min(out.len().saturating_sub(1));
            out[..n].copy_from_slice(&bytes[..n]);
        }
        (Kind::Bool, Value::Int(v)) => {
            put_word(if *v != 0 { SANE_TRUE } else { SANE_FALSE }, &mut out)
        }
        (actual, given) => {
            return Err(SaneError::BadValue(format!(
                "cannot set a {} option to {}",
                kind_str(actual),
                kind_str(given.kind())
            )))
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whole-number fixed values print as integers, halves keep their digits.
    #[test]
    fn fixed_formatting() {
        assert_eq!(fmt_fixed(300.0), "300");
        assert_eq!(fmt_fixed(1.5), "1.500");
        assert_eq!(Value::Fixed(SANE_UNFIX(SANE_FIX(2.25))).display(), "2.250");
    }

    #[test]
    fn encode_matches_descriptor_type() {
        let int_opt = OptionDescriptor {
            index: 1,
            name: "resolution".into(),
            title: String::new(),
            desc: String::new(),
            kind: Kind::Int,
            unit: Unit::Dpi,
            size: 4,
            cap: SANE_CAP_SOFT_SELECT,
            constraint: Constraint::None,
        };
        let bytes = encode(&int_opt, &Value::Int(300)).unwrap();
        assert_eq!(decode(&int_opt, &bytes), Value::Int(300));

        let fixed_opt = OptionDescriptor {
            size: 4,
            kind: Kind::Fixed,
            ..int_opt.clone()
        };
        let bytes = encode(&fixed_opt, &Value::Fixed(210.0)).unwrap();
        assert_eq!(decode(&fixed_opt, &bytes), Value::Fixed(210.0));

        let str_opt = OptionDescriptor {
            size: 8,
            kind: Kind::Str,
            constraint: Constraint::Strings(vec!["Color".into()]),
            ..int_opt.clone()
        };
        let bytes = encode(&str_opt, &Value::Str("Gray".into())).unwrap();
        assert_eq!(decode(&str_opt, &bytes), Value::Str("Gray".into()));

        let bad = OptionDescriptor {
            kind: Kind::Button,
            ..int_opt.clone()
        };
        assert!(encode(&bad, &Value::Int(1)).is_err());
    }

    /// Compile-time proof that the type system still forbids moving a device
    /// off its worker thread: if `Device` ever becomes `Send`, the unqualified
    /// `probe()` below stops compiling with "multiple applicable items in
    /// scope" (the dead-code lint on `Narrow` is the passing case).
    mod not_send {
        #![allow(dead_code)]
        use crate::device::Device;
        pub struct Wrapper<T>(std::marker::PhantomData<T>);
        pub trait Fallback {
            fn probe();
        }
        impl<T> Fallback for Wrapper<T> {
            fn probe() {}
        }
        pub trait Narrow {
            fn probe();
        }
        impl<T: Send> Narrow for Wrapper<T> {
            fn probe() {}
        }
        #[allow(dead_code)]
        const _: fn() = || {
            <Wrapper<Device> as Fallback>::probe();
            // Ambiguous only when Device: Send.
            Wrapper::<Device>::probe();
        };
    }
}
