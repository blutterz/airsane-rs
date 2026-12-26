//! Length-prefixed frames on the socket between the daemon and the process that
//! holds a scanner.
//!
//! Two sockets, not one: the control socket carries requests and small replies,
//! the data socket carries nothing but raster bytes. Sharing one stream would
//! make a `Cancel` wait behind the page it is supposed to interrupt, and a
//! scanner hands over tens of megabytes per page.
//!
//! The writer owns the whole frame, so an `EPIPE` from a client that hung up
//! mid-page arrives as a single error on the request rather than as half a
//! header — which is the difference between closing one job and losing the
//! stream for the device.

use crate::device::{OptionDescriptor, Value};
use crate::worker::SaneError;
use airsane_sys::{SANE_Int, SANE_Parameters, SANE_Status};
use std::io::{self, Read, Write};

/// Largest control frame accepted. Every descriptor of every option, with its
/// help text, is a few kilobytes; anything larger means the stream is
/// misaligned, and reading on would allocate whatever the garbage declares.
const MAX_FRAME: u32 = 16 * 1024 * 1024;

/// One request from the daemon to the process holding the device.
///
/// Mirrors [`crate::SaneWorker`]'s methods so the two can be swapped at the
/// call site. `Cancel` and `Close` answer nothing: the first is answered by the
/// in-flight `Read` returning whatever status `sane_cancel` left it with, the
/// second by the process exiting.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Req {
    Options,
    Get {
        name: String,
    },
    Set {
        name: String,
        value: Value,
    },
    Button {
        name: String,
    },
    Parameters,
    Start,
    /// Ask for at most `want` bytes; they arrive on the data socket.
    Read {
        want: u32,
    },
    Cancel,
    Close,
}

/// One reply, or the notification that image bytes follow.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Rep {
    /// What the backend calls itself and which scanners it reports, from the one
    /// process that is allowed to load it. `reason` is only read when `version` is
    /// `None`: it is the loader's own words, and the daemon cannot produce them
    /// without loading the library it just failed to find.
    Probe {
        version: Option<String>,
        reason: Option<String>,
        devices: Vec<crate::DeviceInfo>,
    },
    Options(Vec<OptionDescriptor>),
    Value(Value),
    /// `info` is the `SANE_Info` word. It travels because it is the only way the
    /// daemon learns a set reloaded the option model (`SANE_INFO_RELOAD_OPTIONS`)
    /// without a second round trip that could race another request.
    Set {
        info: SANE_Int,
    },
    Parameters(SANE_Parameters),
    /// `len` bytes on the data socket, then this SANE status. `len` is 0 with a
    /// status other than `SANE_STATUS_GOOD` when the read failed.
    Read {
        len: u32,
        status: SANE_Status,
    },
    Done,
    Error(SaneError),
}

/// `Err` on a stream that cannot be trusted any further. The caller treats that
/// as a dead peer, which is the only safe reading: the framing is a strict
/// sequence, so anything past a bad length is unknowable.
impl Req {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut e = Enc::new();
        match self {
            Req::Options => e.put_tag(TAG_OPTIONS),
            Req::Get { name } => {
                e.put_tag(TAG_GET);
                e.put_str(name);
            }
            Req::Set { name, value } => {
                e.put_tag(TAG_SET);
                e.put_str(name);
                codec::put_value(&mut e, value);
            }
            Req::Button { name } => {
                e.put_tag(TAG_BUTTON);
                e.put_str(name);
            }
            Req::Parameters => e.put_tag(TAG_PARAMETERS),
            Req::Start => e.put_tag(TAG_START),
            Req::Read { want } => {
                e.put_tag(TAG_READ);
                e.put_i32(*want as SANE_Int);
            }
            Req::Cancel => e.put_tag(TAG_CANCEL),
            Req::Close => e.put_tag(TAG_CLOSE),
        }
        e.done()
    }

    pub(crate) fn decode(frame: &[u8]) -> io::Result<Req> {
        let mut d = Dec::new(frame);
        let req = match d.get_tag()? {
            TAG_OPTIONS => Req::Options,
            TAG_GET => Req::Get { name: d.get_str()? },
            TAG_SET => Req::Set {
                name: d.get_str()?,
                value: codec::get_value(&mut d)?,
            },
            TAG_BUTTON => Req::Button { name: d.get_str()? },
            TAG_PARAMETERS => Req::Parameters,
            TAG_START => Req::Start,
            TAG_READ => Req::Read {
                want: d.get_u32()?,
            },
            TAG_CANCEL => Req::Cancel,
            TAG_CLOSE => Req::Close,
            other => return Err(bad_tag("request", other)),
        };
        d.end()?;
        Ok(req)
    }

    pub(crate) fn send(&self, w: &mut impl Write) -> io::Result<()> {
        send(w, &self.encode())
    }

    pub(crate) fn recv(r: &mut impl Read) -> io::Result<Option<Req>> {
        recv(r)?.map(|frame| Req::decode(&frame)).transpose()
    }
}

impl Rep {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut e = Enc::new();
        match self {
            Rep::Probe {
                version,
                reason,
                devices,
            } => {
                e.put_tag(TAG_PROBE);
                put_opt_str(&mut e, version.as_deref());
                put_opt_str(&mut e, reason.as_deref());
                e.put_len(devices.len());
                for device in devices {
                    codec::put_device(&mut e, device);
                }
            }
            Rep::Options(options) => {
                e.put_tag(TAG_OPTIONS);
                e.put_len(options.len());
                for option in options {
                    codec::put_option(&mut e, option);
                }
            }
            Rep::Value(value) => {
                e.put_tag(TAG_VALUE);
                codec::put_value(&mut e, value);
            }
            Rep::Set { info } => {
                e.put_tag(TAG_SET);
                e.put_i32(*info);
            }
            Rep::Parameters(params) => {
                e.put_tag(TAG_PARAMETERS);
                codec::put_params(&mut e, params);
            }
            Rep::Read { len, status } => {
                e.put_tag(TAG_READ);
                e.put_i32(*len as SANE_Int);
                e.put_i32(*status);
            }
            Rep::Done => e.put_tag(TAG_DONE),
            Rep::Error(error) => {
                e.put_tag(TAG_ERROR);
                codec::put_error(&mut e, error);
            }
        }
        e.done()
    }

    pub(crate) fn decode(frame: &[u8]) -> io::Result<Rep> {
        let mut d = Dec::new(frame);
        let rep = match d.get_tag()? {
            TAG_PROBE => {
                let version = get_opt_str(&mut d)?;
                let reason = get_opt_str(&mut d)?;
                let n = d.get_len()?;
                let mut devices = Vec::with_capacity(n.min(LIMIT));
                for _ in 0..n {
                    devices.push(codec::get_device(&mut d)?);
                }
                Rep::Probe {
                    version,
                    reason,
                    devices,
                }
            }
            TAG_OPTIONS => {
                let n = d.get_len()?;
                let mut options = Vec::with_capacity(n.min(LIMIT));
                for _ in 0..n {
                    options.push(codec::get_option(&mut d)?);
                }
                Rep::Options(options)
            }
            TAG_VALUE => Rep::Value(codec::get_value(&mut d)?),
            TAG_SET => Rep::Set { info: d.get_i32()? },
            TAG_PARAMETERS => Rep::Parameters(codec::get_params(&mut d)?),
            TAG_READ => Rep::Read {
                len: d.get_u32()?,
                status: d.get_i32()?,
            },
            TAG_DONE => Rep::Done,
            TAG_ERROR => Rep::Error(codec::get_error(&mut d)?),
            other => return Err(bad_tag("reply", other)),
        };
        d.end()?;
        Ok(rep)
    }

    pub(crate) fn send(&self, w: &mut impl Write) -> io::Result<()> {
        send(w, &self.encode())
    }

    pub(crate) fn recv(r: &mut impl Read) -> io::Result<Option<Rep>> {
        recv(r)?.map(|frame| Rep::decode(&frame)).transpose()
    }
}

const TAG_OPTIONS: u8 = 1;
const TAG_GET: u8 = 2;
const TAG_SET: u8 = 3;
const TAG_BUTTON: u8 = 4;
const TAG_PARAMETERS: u8 = 5;
const TAG_START: u8 = 6;
const TAG_READ: u8 = 7;
const TAG_CANCEL: u8 = 8;
const TAG_CLOSE: u8 = 9;
const TAG_VALUE: u8 = 10;
const TAG_DONE: u8 = 11;
const TAG_ERROR: u8 = 12;
const TAG_PROBE: u8 = 13;

/// A string that may be absent, which is a shape the probe answer needs: the
/// version is missing exactly when the reason is present.
fn put_opt_str(e: &mut Enc, v: Option<&str>) {
    e.put_bool(v.is_some());
    if let Some(text) = v {
        e.put_str(text);
    }
}

fn get_opt_str(d: &mut Dec) -> io::Result<Option<String>> {
    if d.get_bool()? {
        Ok(Some(d.get_str()?))
    } else {
        Ok(None)
    }
}

/// Cap on `Vec::with_capacity`: the count itself is trusted enough to loop on,
/// but not to reserve before the elements have been read.
const LIMIT: usize = 4096;

/// Write `body` as one frame.
pub(crate) fn send(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    debug_assert!(body.len() <= MAX_FRAME as usize);
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as SANE_Int).to_le_bytes());
    frame.extend_from_slice(body);
    w.write_all(&frame)
}

/// Read one frame. `Ok(None)` is a clean end of stream between frames — the peer
/// exited, which is how a shutdown is distinguished from a crash.
pub(crate) fn recv(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut head = [0u8; 4];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Err(truncated()),
            n => got += n,
        }
    }
    let len = SANE_Int::from_le_bytes(head);
    if len < 0 || len as u32 > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {len}"),
        ));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    Ok(Some(body))
}

fn truncated() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "frame ended early")
}

fn bad_tag(what: &str, tag: u8) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unknown {what} tag {tag}"),
    )
}

pub(crate) struct Enc(Vec<u8>);

impl Enc {
    fn new() -> Enc {
        Enc(Vec::new())
    }

    fn done(self) -> Vec<u8> {
        self.0
    }

    fn put_tag(&mut self, tag: u8) {
        self.0.push(tag);
    }

    fn put_bool(&mut self, v: bool) {
        self.put_tag(u8::from(v));
    }

    fn put_i32(&mut self, v: SANE_Int) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    /// As bits, not decimal: a decimal round trip would turn 0.1 into 0.100 and
    /// a geometry margin into a slightly different frame than `scanimage` gets.
    fn put_f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_bits().to_le_bytes());
    }

    fn put_len(&mut self, n: usize) {
        self.put_i32(n as SANE_Int);
    }

    fn put_bytes(&mut self, b: &[u8]) {
        self.put_len(b.len());
        self.0.extend_from_slice(b);
    }

    fn put_str(&mut self, s: &str) {
        self.put_bytes(s.as_bytes());
    }
}

pub(crate) struct Dec<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Dec<'a> {
    fn new(buf: &'a [u8]) -> Dec<'a> {
        Dec { buf, at: 0 }
    }

    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        // Measured against what is left so a hostile length cannot overflow.
        if n > self.buf.len() - self.at {
            return Err(truncated());
        }
        let out = &self.buf[self.at..self.at + n];
        self.at += n;
        Ok(out)
    }

    fn get_tag(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn get_bool(&mut self) -> io::Result<bool> {
        match self.get_tag()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(bad_tag("boolean", other)),
        }
    }

    fn get_i32(&mut self) -> io::Result<SANE_Int> {
        let b = self.take(4)?;
        Ok(SANE_Int::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Lengths and sizes travel signed because SANE does, but a negative one is
    /// damage rather than a value, and casting it silently would turn it into a
    /// huge request.
    fn get_u32(&mut self) -> io::Result<u32> {
        let v = self.get_i32()?;
        u32::try_from(v)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("negative size {v}")))
    }

    fn get_f64(&mut self) -> io::Result<f64> {
        let b = self.take(8)?;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(b);
        Ok(f64::from_bits(u64::from_le_bytes(raw)))
    }

    fn get_len(&mut self) -> io::Result<usize> {
        let n = self.get_i32()?;
        if n < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("negative length {n}"),
            ));
        }
        Ok(n as usize)
    }

    fn get_bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.get_len()?;
        Ok(self.take(n)?.to_vec())
    }

    fn get_str(&mut self) -> io::Result<String> {
        // The other side only ever writes UTF-8, so anything else is damage.
        String::from_utf8(self.get_bytes()?).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("not utf-8: {e}"))
        })
    }

    /// A frame whose bytes were not all consumed means the two ends disagree
    /// about a shape; catching it here beats reading the next frame out of
    /// alignment.
    fn end(&self) -> io::Result<()> {
        if self.at == self.buf.len() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} trailing bytes in frame", self.buf.len() - self.at),
            ))
        }
    }
}

/// Encoding of the values themselves, kept apart so the round-trip tests name
/// the shapes that are easy to lose. Tags are numbered once per position in the
/// stream, so a value tag and a kind tag may share a number.
mod codec {
    use super::{Dec, Enc};
    use crate::device::{Constraint, Kind, OptionDescriptor, Unit, Value};
    use crate::worker::SaneError;
    use airsane_sys::SANE_Parameters;
    use std::io;

    fn kind_tag(v: Kind) -> u8 {
        match v {
            Kind::Bool => 1,
            Kind::Int => 2,
            Kind::Fixed => 3,
            Kind::Str => 4,
            Kind::Button => 5,
            Kind::Group => 6,
            Kind::Unknown => 7,
        }
    }

    fn kind_of(tag: u8) -> Option<Kind> {
        Some(match tag {
            1 => Kind::Bool,
            2 => Kind::Int,
            3 => Kind::Fixed,
            4 => Kind::Str,
            5 => Kind::Button,
            6 => Kind::Group,
            7 => Kind::Unknown,
            _ => return None,
        })
    }

    fn unit_tag(v: Unit) -> u8 {
        match v {
            Unit::None => 1,
            Unit::Pixel => 2,
            Unit::Bit => 3,
            Unit::Mm => 4,
            Unit::Dpi => 5,
            Unit::Percent => 6,
            Unit::Microsecond => 7,
            Unit::Unknown => 8,
        }
    }

    fn unit_of(tag: u8) -> Option<Unit> {
        Some(match tag {
            1 => Unit::None,
            2 => Unit::Pixel,
            3 => Unit::Bit,
            4 => Unit::Mm,
            5 => Unit::Dpi,
            6 => Unit::Percent,
            7 => Unit::Microsecond,
            8 => Unit::Unknown,
            _ => return None,
        })
    }

    pub(crate) fn put_value(e: &mut Enc, v: &Value) {
        match v {
            Value::Bool(v) => {
                e.put_tag(1);
                e.put_bool(*v);
            }
            Value::Int(v) => {
                e.put_tag(2);
                e.put_i32(*v);
            }
            Value::Fixed(v) => {
                e.put_tag(3);
                e.put_f64(*v);
            }
            Value::Str(v) => {
                e.put_tag(4);
                e.put_str(v);
            }
            Value::Button => e.put_tag(5),
            Value::Group => e.put_tag(6),
            Value::Raw(v) => {
                e.put_tag(7);
                e.put_bytes(v);
            }
        }
    }

    pub(crate) fn get_value(d: &mut Dec) -> io::Result<Value> {
        Ok(match d.get_tag()? {
            1 => Value::Bool(d.get_bool()?),
            2 => Value::Int(d.get_i32()?),
            3 => Value::Fixed(d.get_f64()?),
            4 => Value::Str(d.get_str()?),
            5 => Value::Button,
            6 => Value::Group,
            // Byte for byte, deliberately not a string: an option this build
            // cannot decode still has to survive the trip unchanged.
            7 => Value::Raw(d.get_bytes()?),
            other => return Err(super::bad_tag("value", other)),
        })
    }

    pub(crate) fn put_constraint(e: &mut Enc, c: &Constraint) {
        match c {
            Constraint::None => e.put_tag(1),
            Constraint::Range { min, max, quant } => {
                e.put_tag(2);
                put_value(e, min);
                put_value(e, max);
                // Absent and present are different answers, and the difference
                // is visible to a client: a range with no quantum is a
                // continuous slider, one with it is the stepped resolution list
                // Windows shows. Dropping the field empties that list.
                match quant {
                    None => e.put_tag(3),
                    Some(v) => {
                        e.put_tag(4);
                        put_value(e, v);
                    }
                }
            }
            Constraint::Values(vs) => {
                e.put_tag(5);
                e.put_len(vs.len());
                for v in vs {
                    put_value(e, v);
                }
            }
            Constraint::Strings(vs) => {
                e.put_tag(6);
                e.put_len(vs.len());
                for v in vs {
                    e.put_str(v);
                }
            }
        }
    }

    pub(crate) fn get_constraint(d: &mut Dec) -> io::Result<Constraint> {
        Ok(match d.get_tag()? {
            1 => Constraint::None,
            2 => {
                let min = get_value(d)?;
                let max = get_value(d)?;
                let tag = d.get_tag()?;
                let quant = match tag {
                    3 => None,
                    4 => Some(get_value(d)?),
                    other => return Err(super::bad_tag("quantum", other)),
                };
                Constraint::Range { min, max, quant }
            }
            5 => Constraint::Values(get_each(d, get_value)?),
            6 => Constraint::Strings(get_each(d, |d| d.get_str())?),
            other => return Err(super::bad_tag("constraint", other)),
        })
    }

    /// Count first, then that many elements — the only way a list keeps its
    /// order across the boundary without delimiters that strings can contain.
    fn get_each<T>(
        d: &mut Dec,
        mut one: impl FnMut(&mut Dec) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        let n = d.get_len()?;
        let mut out = Vec::with_capacity(n.min(super::LIMIT));
        for _ in 0..n {
            out.push(one(d)?);
        }
        Ok(out)
    }

    pub(crate) fn put_option(e: &mut Enc, o: &OptionDescriptor) {
        e.put_i32(o.index);
        e.put_str(&o.name);
        e.put_str(&o.title);
        e.put_str(&o.desc);
        e.put_tag(kind_tag(o.kind));
        e.put_tag(unit_tag(o.unit));
        // `size` of -1 means a variable-length string option; it is a signed
        // field precisely so that sentinel survives.
        e.put_i32(o.size);
        e.put_i32(o.cap);
        put_constraint(e, &o.constraint);
    }

    pub(crate) fn get_option(d: &mut Dec) -> io::Result<OptionDescriptor> {
        let index = d.get_i32()?;
        let name = d.get_str()?;
        let title = d.get_str()?;
        let desc = d.get_str()?;
        let tag = d.get_tag()?;
        let kind = kind_of(tag).ok_or_else(|| super::bad_tag("kind", tag))?;
        let tag = d.get_tag()?;
        let unit = unit_of(tag).ok_or_else(|| super::bad_tag("unit", tag))?;
        let size = d.get_i32()?;
        let cap = d.get_i32()?;
        let constraint = get_constraint(d)?;
        Ok(OptionDescriptor {
            index,
            name,
            title,
            desc,
            kind,
            unit,
            size,
            cap,
            constraint,
        })
    }

    pub(crate) fn put_params(e: &mut Enc, p: &SANE_Parameters) {
        e.put_i32(p.format);
        e.put_i32(p.last_frame);
        e.put_i32(p.bytes_per_line);
        e.put_i32(p.pixels_per_line);
        e.put_i32(p.lines);
        e.put_i32(p.depth);
    }

    pub(crate) fn get_params(d: &mut Dec) -> io::Result<SANE_Parameters> {
        Ok(SANE_Parameters {
            format: d.get_i32()?,
            last_frame: d.get_i32()?,
            bytes_per_line: d.get_i32()?,
            pixels_per_line: d.get_i32()?,
            lines: d.get_i32()?,
            depth: d.get_i32()?,
        })
    }

    pub(crate) fn put_device(e: &mut Enc, d: &crate::DeviceInfo) {
        e.put_str(&d.name);
        e.put_str(&d.vendor);
        e.put_str(&d.model);
        e.put_str(&d.stype);
    }

    pub(crate) fn get_device(d: &mut Dec) -> io::Result<crate::DeviceInfo> {
        Ok(crate::DeviceInfo {
            name: d.get_str()?,
            vendor: d.get_str()?,
            model: d.get_str()?,
            stype: d.get_str()?,
        })
    }

    pub(crate) fn put_error(e: &mut Enc, err: &SaneError) {
        match err {
            SaneError::NoBackend => e.put_tag(1),
            SaneError::Sane { status, message } => {
                e.put_tag(2);
                e.put_i32(*status);
                e.put_str(message);
            }
            SaneError::UnknownOption(n) => {
                e.put_tag(3);
                e.put_str(n);
            }
            SaneError::BadValue(n) => {
                e.put_tag(4);
                e.put_str(n);
            }
            // Tag 5 grew a string. A parent and a child of different builds mis-frame
            // it, and that is affordable: the frame only travels when the child is
            // already dead, so the stream is being thrown away either way, and the pair
            // is the same binary except across a hand-replaced upgrade.
            SaneError::Gone(why) => {
                e.put_tag(5);
                e.put_str(why);
            }
            SaneError::Io(n) => {
                e.put_tag(6);
                e.put_str(n);
            }
            SaneError::Stuck(n) => {
                e.put_tag(7);
                e.put_str(n);
            }
        }
    }

    pub(crate) fn get_error(d: &mut Dec) -> io::Result<SaneError> {
        Ok(match d.get_tag()? {
            1 => SaneError::NoBackend,
            2 => SaneError::Sane {
                status: d.get_i32()?,
                message: d.get_str()?,
            },
            3 => SaneError::UnknownOption(d.get_str()?),
            4 => SaneError::BadValue(d.get_str()?),
            5 => SaneError::Gone(d.get_str()?),
            6 => SaneError::Io(d.get_str()?),
            7 => SaneError::Stuck(d.get_str()?),
            other => return Err(super::bad_tag("error", other)),
        })
    }
}

#[cfg(test)]
mod tests;
