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
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// How long a device child gets to close the device it was given.
///
/// Nobody waits for this inline; see [`Proxy::leave`]. It is long because the thing
/// it is waiting for is a backend inside `sane_exit`, letting go of a USB interface —
/// and a `SIGKILL` that lands in the middle of that is how a scanner is left in a
/// scan session for every process that comes after.
const GOODBYE: Duration = Duration::from_secs(30);
const GOODBYE_POLL: Duration = Duration::from_millis(50);
/// How long [`Proxy::ending`] gives an exited child to become reportable.
///
/// Two hundred milliseconds, because the sentence it is chasing is the one a human
/// reads to decide whether the backend crashed. Past that the process really is
/// running, which is its own answer and the reason this is bounded rather than a
/// `wait()`.
const ENDING_TRIES: usize = 20;
const ENDING_POLL: Duration = Duration::from_millis(10);
/// How long a child that is *inside* the backend gets before it is stopped anyway.
///
/// A child parked in `sane_open` may come out of it, and the process that comes out
/// releases the interface the way the backend means it to. A child left forever is a
/// scanner no one can open and a thread in the daemon waiting on it, so the wait ends
/// — at a limit far past any healthy release, because the kill is the failure this
/// whole budget exists to avoid, not the thing to reach for first.
const GOODBYE_LIMIT: Duration = Duration::from_secs(600);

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
    /// Whether the child has a request of ours in it. A child that is inside
    /// `sane_open` or `sane_read` is not ignoring the goodbye, it is in the backend,
    /// and [`Proxy::leave`] treats the two apart.
    in_call: AtomicBool,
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
            in_call: AtomicBool::new(false),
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

    /// How this child ended, for the error that says it is gone.
    ///
    /// `Gone` on its own covers three different failures — the backend took its own
    /// process down, the child was stopped by somebody else, and the child finished
    /// leaving and simply closed the pipe behind it — and from a request that stopped
    /// being answered they are identical. `waitpid` is what separates them, and the
    /// answer costs nothing to ask for: an exited child stays waitable until this side
    /// reaps it, and the process id is the one thing that ties the sentence to `ps` or
    /// to a kernel log line about a faulting address.
    ///
    /// The one thing it does cost is a short wait. The descriptors are released before
    /// the exit is reportable, so a caller woken by an ended stream can ask while the
    /// kernel still shows a running process; measured on the box, the stand-in that
    /// `exit 3`s answered "pid is still running" on most attempts. This only runs on a
    /// request that has already failed, and the answer is the whole point of the error,
    /// so it is polled out rather than guessed at.
    fn ending(&self) -> String {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            // `leave` has already taken the child, so the goodbye thread owns the
            // answer to where it went and this side has nothing left to ask.
            None => String::new(),
            Some(child) => {
                let pid = child.id();
                for _ in 0..ENDING_TRIES {
                    match child.try_wait() {
                        Ok(Some(status)) => return how_ended(pid, Some(status)),
                        Ok(None) => thread::sleep(ENDING_POLL),
                        // Reaped by anything other than this `Child` — the pid is gone
                        // and the only honest remaining sentence is that it is not here.
                        Err(e) => return format!("pid {pid} was reaped elsewhere: {e}"),
                    }
                }
                how_ended(pid, None)
            }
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
    ///
    /// Asking for it also settles the question of how this process may be stopped.
    /// A cancel is only ever sent to a backend that has not come back, and a backend
    /// that ignores one is still inside `sane_read`, and will be inside `sane_close`
    /// when the `Close` behind it arrives — so from here the child counts as busy
    /// whatever the reply bookkeeping says, since the last reply was the read we are
    /// cancelling and an answer that arrives afterwards clears it again. The cost of
    /// being wrong in this direction is a scanner held by a visible process for
    /// longer; the cost of the other is the interface returning to the kernel
    /// mid-conversation, which is the failure no restart repairs.
    pub fn request_cancel(&self) {
        self.in_call.store(true, Ordering::SeqCst);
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
        let in_call = self.in_call.load(Ordering::SeqCst);
        thread::spawn(move || retire(&name, &mut child, budget, in_call));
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
        self.proxy.in_call.store(true, Ordering::SeqCst);
        req.send(&mut *writer)
            .map_err(|e| gone_if(e, &self.proxy.name, || self.proxy.ending()))?;
        drop(writer);
        let mut reader = self.proxy.reader.lock().unwrap_or_else(|e| e.into_inner());
        let rep = Rep::recv(&mut *reader)
            .map_err(|e| gone_if(e, &self.proxy.name, || self.proxy.ending()))?
            // A clean end of stream is a child that exited between requests.
            .ok_or_else(|| SaneError::Gone(self.proxy.ending()))?;
        // The child has answered, so whatever it was doing is over as far as this
        // socket can tell — `Stuck` excepted, whose whole meaning is that a thread of
        // the child's is still inside the backend. The flag stays set when the child
        // did not answer either way: a request that died mid-reply is the same hazard
        // seen from this side, and that is what [`Proxy::leave`] must not interrupt.
        if !matches!(rep, Rep::Error(SaneError::Stuck(_))) {
            self.proxy.in_call.store(false, Ordering::SeqCst);
        }
        Ok(rep)
    }

    /// The bytes announced by a `Rep::Read`. Failing to get all of them leaves
    /// the stream short by whatever was missing, so the next caller cannot be
    /// handed a mid-page read.
    fn bytes(&self, len: usize) -> Result<Vec<u8>, SaneError> {
        let mut pixels = self.proxy.pixels.lock().unwrap_or_else(|e| e.into_inner());
        let mut buf = vec![0u8; len];
        match pixels.read_exact(&mut buf) {
            Ok(()) => Ok(buf),
            Err(e) if matches!(e.kind(), io::ErrorKind::UnexpectedEof) => {
                Err(SaneError::Gone(self.proxy.ending()))
            }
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
    let found = std::env::current_exe()
        .map_err(|e| SaneError::Io(format!("cannot find this executable to re-exec: {e}")))?;
    if found.exists() {
        return Ok(found);
    }
    match replaced(&found) {
        Some(path) => Ok(path),
        None => Err(SaneError::Io(format!(
            "{found:?} is no longer a program a child could start from"
        ))),
    }
}

const DELETED: &str = " (deleted)";

/// Where the binary that this process was execed from now lives, if the name
/// `current_exe` reported is the kernel's note of a replaced file rather than a
/// path.
///
/// `deploy.sh build` overwrites the release binary while the daemon built from the
/// old one is still serving, and `/proc/self/exe` then reads
/// `/opt/.../airsand (deleted)`. Taking that name literally is an `ENOENT` on every
/// child: the daemon keeps answering documents and cannot scan, which is a worse
/// failure than a new child under an old parent. The two meet only at the tagged
/// protocol, and a frame either side has never heard of is refused rather than
/// guessed, so a mismatch fails as an error the daemon logs.
fn replaced(found: &Path) -> Option<PathBuf> {
    let bare = found.to_str()?.strip_suffix(DELETED)?;
    let path = PathBuf::from(bare);
    path.exists().then_some(path)
}

fn io_err(e: io::Error) -> SaneError {
    SaneError::Io(e.to_string())
}

/// A closed pipe is the child dying, which is the one thing a request cannot
/// survive: `Gone` withdraws the scanner and lets the daemon start a new process.
/// A refusal that arrives as a frame is the other case — the device said no, in the
/// backend's own words, and those words are the reason the log line gets.
fn gone_if(e: io::Error, name: &str, why: impl FnOnce() -> String) -> SaneError {
    match e.kind() {
        io::ErrorKind::BrokenPipe
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::UnexpectedEof => SaneError::Gone(why()),
        _ => SaneError::Io(format!("{name}: {e}")),
    }
}

/// One child's ending, in the few words that belong in an error message.
fn how_ended(pid: u32, status: Option<std::process::ExitStatus>) -> String {
    let Some(status) = status else {
        // Alive, and not answering. Worth saying, because it is the case where the
        // device is held by a process anyone can see rather than by nothing at all.
        return format!("pid {pid} is still running");
    };
    // `code()` is `None` for a signal death and `signal()` is `None` for an exit, so
    // the pair says which of the two happened without reading the platform's own
    // wording. A backend that faults leaves the signal; `SIGKILL` leaves a signal too,
    // and that one names whoever reached for it.
    match (status.signal(), status.code()) {
        (Some(signal), _) => format!("pid {pid} died of signal {signal}"),
        (None, Some(code)) => format!("pid {pid} exited with status {code}"),
        _ => format!("pid {pid}: {status}"),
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
    let pid = child.id();
    let ended = retire("the backend probe", &mut child, PROBE_EXIT, false);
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
        // here. The address space that took the hit is already gone, but the kernel
        // kept one useful fact about it, and this is the only place it can still be
        // asked: after a `None` reply the child is reaped, and a reaped crash leaves no
        // trace anyone can read.
        None => Err(SaneError::Gone(how_ended(pid, ended))),
    }
}

/// Let the child leave on its own, then stop it.
///
/// Shared by the two kinds of child. What the caller is willing to wait differs: a
/// probe holds no device open and its daemon is still starting up, while a device
/// child is holding one and is not on anybody's request path.
///
/// `in_call` is whether this process had one of our requests in it when it was told to
/// go. A child in `sane_open` or `sane_read` is not slow to obey, it is inside a backend
/// that has stopped answering, and ending it there is the one thing that can outlive the
/// process: the interface goes back to the kernel mid-conversation and the scanner needs
/// a power cycle before anything can open it again. Such a child is left running to the
/// limit, and the log says so, because a scanner held by a living process is a thing a
/// person can see in `ps`, and a scanner stranded in a half-open session is not.
///
/// The return is how the child died, when this is the one that saw it: `None` covers a
/// child still running at the limit, which is the case the caller has to describe without
/// a status.
fn retire(
    what: &str,
    child: &mut Child,
    budget: Duration,
    in_call: bool,
) -> Option<std::process::ExitStatus> {
    let started = std::time::Instant::now();
    let deadline = if in_call { GOODBYE_LIMIT } else { budget };
    let mut waiting = false;
    while started.elapsed() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if waiting {
            thread::sleep(Duration::from_millis(500));
            continue;
        }
        if in_call && started.elapsed() >= budget {
            waiting = true;
            eprintln!(
                "airsand: {what}: still inside the backend after {}s; left running rather than killed",
                budget.as_secs().max(1)
            );
            continue;
        }
        thread::sleep(GOODBYE_POLL);
    }
    // The one log line this path can produce, and it is worth having: after it the
    // device is the kernel's to give back, which is the reason the next job may be
    // told the scanner is busy for a while for no reason the client can see.
    eprintln!(
        "airsand: {what}: would not leave after {}s; killed",
        deadline.as_secs().max(1)
    );
    let _ = child.kill();
    // `kill` then `wait`, and the status is the answer to a question somebody else is
    // about to ask: a probe that never answered gets its ending into the error that
    // says so. A child stopped here died of our own signal, which is its own reason.
    child.wait().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentence a dead child gets is the whole point of asking, and the three
    /// endings have to be told apart: a backend that faulted, a child that left on its
    /// own, and one that was stopped by us. Only one of those three is this daemon's
    /// doing, and a log that cannot say which is a log that guesses.
    #[test]
    fn the_three_endings_of_one_child_read_differently() {
        // The raw value is a `waitpid` status: the low byte is the signal, the exit code
        // sits above it.
        let faulted = std::process::ExitStatus::from_raw(11);
        let exited = std::process::ExitStatus::from_raw(1 << 8);
        let killed = std::process::ExitStatus::from_raw(9);
        assert_eq!(how_ended(4321, Some(faulted)), "pid 4321 died of signal 11");
        assert_eq!(how_ended(4321, Some(exited)), "pid 4321 exited with status 1");
        assert_eq!(how_ended(4321, Some(killed)), "pid 4321 died of signal 9");
        assert_eq!(how_ended(4321, None), "pid 4321 is still running");
    }

    /// `current_exe` is a read of `/proc/self/exe`, so the name it reports for a
    /// process whose binary was overwritten is the old path with the kernel's note
    /// attached — a path that opens nothing. The build box reaches this state on every
    /// `deploy.sh build` that follows a running daemon.
    #[test]
    fn a_replaced_binary_is_found_at_the_path_the_new_one_lives_at() {
        let dir = std::env::temp_dir().join(format!("airsand-exe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let live = dir.join("airsand");
        std::fs::write(&live, b"#!/bin/sh\nexit 0\n").unwrap();
        let deleted = PathBuf::from(format!("{} (deleted)", live.display()));

        assert_eq!(replaced(&live), None, "a name with no note is already its own path");
        assert_eq!(
            replaced(&dir.join("nothing (deleted)")),
            None,
            "a note over a path where nothing was built is not a program"
        );
        assert_eq!(replaced(Path::new("")), None);
        assert_eq!(replaced(&deleted).as_deref(), Some(live.as_path()));

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
