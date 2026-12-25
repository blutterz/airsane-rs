//! The daemon's half of the boundary.
//!
//! [`Proxy`] answers the same questions as [`crate::SaneWorker`] and costs the
//! daemon nothing but two descriptors: libsane stays in the child, so a backend
//! that overruns a buffer takes down an address space we can replace rather than
//! the process that is answering the LAN.
//!
//! Every call is one request and one reply. Concurrency is deliberately narrow —
//! one round trip at a time, so a reply cannot be read by the thread that did not
//! ask for it — with one exception: writing is allowed outside that lock, because
//! a watchdog's `Cancel` has to reach a scan that is stuck, and the thread waiting
//! for that scan is holding the round trip.

use crate::device::{OptionDescriptor, Value};
use crate::worker::SaneError;
use crate::wire::{Rep, Req};
use airsane_sys::{SANE_Int, SANE_Parameters, SANE_Status};
use std::fs::File;
use std::io;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// How long a device child gets to close the device it was given.
///
/// Nobody waits for this inline; see [`Proxy::leave`]. It is long because the thing
/// it is waiting for is a backend inside `sane_exit`, letting go of a USB interface —
/// and a `SIGKILL` that lands in the middle of that is how a scanner is left in a
/// scan session for every process that comes after. The kill stays as the last resort
/// because the alternative is a device no one can open again until the daemon is
/// restarted.
const GOODBYE: Duration = Duration::from_secs(30);
const GOODBYE_POLL: Duration = Duration::from_millis(50);

pub struct Proxy {
    name: String,
    /// One request/reply pair at a time.
    call: Mutex<()>,
    /// Separate handles for the two directions of one socket, so a cancel can be
    /// written while another thread is blocked reading the answer it follows.
    writer: Mutex<UnixStream>,
    reader: Mutex<UnixStream>,
    /// Raster only, in one direction.
    pixels: Mutex<UnixStream>,
    /// Taken out by [`Proxy::shutdown`], which is what makes it idempotent.
    child: Mutex<Option<Child>>,
}

impl Proxy {
    /// Start the process that will hold `device`.
    ///
    /// Nothing here waits for `sane_open`: the first request is the handshake, and
    /// a child that cannot open the device answers that request with the backend's
    /// own error before it exits, so the reason survives the dead pipe.
    pub fn start(device: &str) -> Result<Proxy, SaneError> {
        Proxy::with_program(&exe()?, device)
    }

    /// As [`Proxy::start`], naming the executable to re-run. A test binary is not
    /// the daemon, so the boundary needs to be told which of the two to become.
    pub fn with_program(program: &std::path::Path, device: &str) -> Result<Proxy, SaneError> {
        let (control, child_control) = UnixStream::pair().map_err(io_err)?;
        let (pixels, child_pixels) = UnixStream::pair().map_err(io_err)?;
        // Cloned before the child exists: a `spawn` that has happened must be
        // followed by nothing that can fail and return, or the process we just
        // started is left holding the device with no one to tell it to stop.
        let writer = control.try_clone().map_err(io_err)?;
        Ok(Proxy {
            name: device.to_string(),
            call: Mutex::new(()),
            writer: Mutex::new(writer),
            reader: Mutex::new(control),
            pixels: Mutex::new(pixels),
            // A socket is not a `Stdio`, and `Stdio` is the one route that survives
            // `exec` without unsafe: both `File` and `Stdio` take an owned descriptor.
            // The child needs no `kill_on_drop` because it watches this socket: a
            // daemon that dies by any means, `panic!` or `SIGKILL` included, leaves
            // EOF in front of its listener, and that listener closes the device.
            child: Mutex::new(Some(
                Command::new(program)
                    .arg(format!("--sane-child={device}"))
                    .stdin(Stdio::from(File::from(OwnedFd::from(child_control))))
                    .stdout(Stdio::from(File::from(OwnedFd::from(child_pixels))))
                    .spawn()
                    .map_err(|e| {
                        SaneError::Io(format!("cannot start the process for {device}: {e}"))
                    })?,
            )),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Process id, for a log line that has to be traceable to a `ps` afterwards.
    pub fn pid(&self) -> Option<u32> {
        self.child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(Child::id)
    }

    /// A dead child means the device is unusable: withdraw the scanner rather
    /// than answer with a stale model.
    pub fn is_alive(&self) -> bool {
        match &mut *self.child.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    pub fn options(&self) -> Result<Vec<OptionDescriptor>, SaneError> {
        let turn = self.hold()?;
        match turn.ask(&Req::Options)? {
            Rep::Options(options) => Ok(options),
            Rep::Error(e) => Err(e),
            other => Err(turn.mismatch("options", &other)),
        }
    }

    pub fn get(&self, name: &str) -> Result<Value, SaneError> {
        let turn = self.hold()?;
        match turn.ask(&Req::Get { name: name.into() })? {
            Rep::Value(value) => Ok(value),
            Rep::Error(e) => Err(e),
            other => Err(turn.mismatch("get", &other)),
        }
    }

    /// As the worker does: the `SANE_Info` word, which is the only way to learn
    /// that a set reloaded the option model without asking a second time and
    /// racing whatever came in between.
    pub fn set(&self, name: &str, value: Value) -> Result<SANE_Int, SaneError> {
        let turn = self.hold()?;
        match turn.ask(&Req::Set { name: name.into(), value })? {
            Rep::Set { info } => Ok(info),
            Rep::Error(e) => Err(e),
            other => Err(turn.mismatch("set", &other)),
        }
    }

    pub fn button(&self, name: &str) -> Result<(), SaneError> {
        let turn = self.hold()?;
        match turn.ask(&Req::Button { name: name.into() })? {
            Rep::Done => Ok(()),
            Rep::Error(e) => Err(e),
            other => Err(turn.mismatch("button", &other)),
        }
    }

    pub fn parameters(&self) -> Result<SANE_Parameters, SaneError> {
        let turn = self.hold()?;
        match turn.ask(&Req::Parameters)? {
            Rep::Parameters(params) => Ok(params),
            Rep::Error(e) => Err(e),
            other => Err(turn.mismatch("parameters", &other)),
        }
    }

    pub fn start_scan(&self) -> Result<SANE_Parameters, SaneError> {
        let turn = self.hold()?;
        match turn.ask(&Req::Start)? {
            Rep::Parameters(params) => Ok(params),
            Rep::Error(e) => Err(e),
            other => Err(turn.mismatch("start", &other)),
        }
    }

    pub fn read(&self, want: usize) -> Result<(Vec<u8>, SANE_Status), SaneError> {
        // The size a caller picks is in kilobytes; the field is 32-bit because
        // `sane_read` answers with a `SANE_Int`.
        let want = u32::try_from(want).unwrap_or(u32::MAX);
        let turn = self.hold()?;
        match turn.ask(&Req::Read { want })? {
            Rep::Read { len, status } => Ok((turn.bytes(len as usize)?, status)),
            Rep::Error(e) => Err(e),
            other => Err(turn.mismatch("read", &other)),
        }
    }

    /// Fire and forget, like the worker's. The job's own thread is parked in
    /// `read`, so this is the only route a timeout or a hung-up client has to a
    /// backend that stopped answering.
    pub fn request_cancel(&self) {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = Req::Cancel.send(&mut *writer);
    }

    /// Ask for a clean exit, then stop being anyone's problem about it.
    pub fn shutdown(&self) {
        self.leave(GOODBYE);
    }

    /// [`Proxy::shutdown`] with the goodbye named.
    ///
    /// The child is watched by a thread of its own rather than by the caller, because
    /// this runs from the drop of a finished job, on the thread that has just answered
    /// a client. A backend that needs seconds to release the scanner must not cost
    /// those seconds to whoever comes next, and it must not be cut short either — so
    /// the waiting moves, it does not shrink. Nothing is left to watch forever: the
    /// sockets this returns are the last ones, and a child that sees EOF on its stdin
    /// closes the device and leaves by itself.
    pub fn leave(&self, budget: Duration) {
        {
            let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            let _ = Req::Close.send(&mut *writer);
        }
        let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let name = self.name.clone();
        thread::spawn(move || retire(&name, &mut child, budget));
    }

    /// Take the child for one round trip.
    fn hold(&self) -> Result<Turn<'_>, SaneError> {
        Ok(Turn {
            // Poisoned only if a panic happened mid-frame, and the stream is then
            // the least of the problems; the child is a separate process either
            // way, so keep the guard and let the framing decide.
            call: self.call.lock().unwrap_or_else(|e| e.into_inner()),
            proxy: self,
        })
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The device belongs to whoever is in the middle of a request.
struct Turn<'a> {
    proxy: &'a Proxy,
    #[allow(dead_code)]
    call: MutexGuard<'a, ()>,
}

impl Turn<'_> {
    fn ask(&self, req: &Req) -> Result<Rep, SaneError> {
        let mut writer = self.proxy.writer.lock().unwrap_or_else(|e| e.into_inner());
        // EPIPE here means the child is already gone, which is the answer the
        // caller needs; anything else is a socket we cannot trust.
        req.send(&mut *writer).map_err(|e| gone_if(e, &self.proxy.name))?;
        drop(writer);
        let mut reader = self.proxy.reader.lock().unwrap_or_else(|e| e.into_inner());
        Rep::recv(&mut *reader)
            .map_err(|e| gone_if(e, &self.proxy.name))?
            // A clean end of stream is a child that exited between requests.
            .ok_or_else(|| SaneError::Gone)
    }

    /// The bytes announced by a `Rep::Read`. Failing to get all of them leaves
    /// the stream short by whatever was missing, so the next caller cannot be
    /// handed a mid-page read.
    fn bytes(&self, len: usize) -> Result<Vec<u8>, SaneError> {
        let mut pixels = self.proxy.pixels.lock().unwrap_or_else(|e| e.into_inner());
        let mut buf = vec![0u8; len];
        match pixels.read_exact(&mut buf) {
            Ok(()) => Ok(buf),
            Err(e) if matches!(e.kind(), io::ErrorKind::UnexpectedEof) => Err(SaneError::Gone),
            Err(e) => Err(SaneError::Io(format!("{}: {e}", self.proxy.name))),
        }
    }

    fn mismatch(&self, what: &str, rep: &Rep) -> SaneError {
        SaneError::Io(format!(
            "{}: child answered {rep:?} to a {what} request",
            self.proxy.name
        ))
    }
}

fn exe() -> Result<PathBuf, SaneError> {
    std::env::current_exe()
        .map_err(|e| SaneError::Io(format!("cannot find this executable to re-exec: {e}")))
}

fn io_err(e: io::Error) -> SaneError {
    SaneError::Io(e.to_string())
}

/// A closed pipe is the child dying, which is the one thing a request cannot
/// survive: `Gone` withdraws the scanner and lets the daemon start a new process.
/// A refusal that arrives as a frame is the other case — the device said no, in the
/// backend's own words, and those words are the reason the log line gets.
fn gone_if(e: io::Error, name: &str) -> SaneError {
    match e.kind() {
        io::ErrorKind::BrokenPipe
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::UnexpectedEof => SaneError::Gone,
        _ => SaneError::Io(format!("{name}: {e}")),
    }
}

/// How long the probe child gets to answer. A backend that looks for scanners on
/// the network takes tens of seconds doing exactly what it was asked, and one that
/// hangs in `sane_get_devices` must not be able to hold the daemon's startup: after
/// this the child is stopped and the daemon comes up with whatever it has.
const PROBE_WAIT: Duration = Duration::from_secs(120);

/// How long the probe child gets to exit after it has answered. Short on purpose, and
/// unlike [`GOODBYE`] waited out inline: this child has opened no scanner, so there is
/// no scan session for a `SIGKILL` to strand, and a daemon whose startup is held up for
/// half a minute by a backend that will not notice its own stdin closed is a daemon
/// that never binds its port.
const PROBE_EXIT: Duration = Duration::from_secs(2);

/// Ask the backend from a process that can be lost.
///
/// This is the daemon's only look at libsane, and it is a look rather than a call
/// because of the failure this rewrite exists for: a USB scanner going away at the
/// wrong moment takes the backend with it, and when the backend is mapped into the
/// process that is answering the LAN, the daemon goes too. One `exec`, one reply,
/// one exit — a crash there costs a device list.
pub fn probe(local_only: bool) -> Result<crate::Probe, SaneError> {
    let (answer, child_answer) = UnixStream::pair().map_err(io_err)?;
    let mut child = Command::new(exe()?)
        .arg(format!(
            "--sane-probe={}",
            if local_only { "local" } else { "all" }
        ))
        // The reply goes to stdout for the same reason the per-device sockets do:
        // `Stdio` is the one route that survives `exec`. Stderr is left alone, so
        // whatever the backend complains about still reaches the journal.
        .stdin(Stdio::null())
        .stdout(Stdio::from(File::from(OwnedFd::from(child_answer))))
        .spawn()
        .map_err(|e| SaneError::Io(format!("cannot start the backend probe: {e}")))?;
    answer
        .set_read_timeout(Some(PROBE_WAIT))
        .map_err(io_err)?;
    let rep = Rep::recv(&mut &answer).map_err(io_err);
    retire("the backend probe", &mut child, PROBE_EXIT);
    match rep? {
        Some(Rep::Probe {
            version,
            reason,
            devices,
        }) => Ok(crate::Probe {
            version,
            reason,
            devices,
        }),
        Some(other) => Err(SaneError::Io(format!(
            "the probe child answered {other:?} instead of a backend"
        ))),
        // Exited without saying anything, which is what a crash looks like from
        // here. The address space that took the hit is already gone.
        None => Err(SaneError::Gone),
    }
}

/// Let the child leave on its own, then stop it.
///
/// Shared by the two kinds of child. What the caller is willing to wait differs: a
/// probe holds no device open and its daemon is still starting up, while a device
/// child is holding one and is not on anybody's request path.
fn retire(what: &str, child: &mut Child, budget: Duration) {
    let started = std::time::Instant::now();
    while started.elapsed() < budget {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(GOODBYE_POLL);
    }
    // The one log line this path can produce, and it is worth having: after it the
    // device is the kernel's to give back, which is the reason the next job may be
    // told the scanner is busy for a while for no reason the client can see.
    eprintln!(
        "airsand: {what}: would not leave after {}s; killed",
        budget.as_secs().max(1)
    );
    let _ = child.kill();
    let _ = child.wait();
}
