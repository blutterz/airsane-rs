//! The per-device worker thread: the only place a `SANE_Handle` is touched.
//!
//! Everything a caller elsewhere in the daemon wants done to the device is
//! boxed and sent in; the caller blocks for the result. The purge thread, the
//! timeout checker and the HTTP handlers therefore never hold a handle, which
//! is precisely the bug in AirSane's C++ original (`~ScanJob` running
//! `sane_close` on the purge thread after the job's own worker had been joined,
//! on a device `epsonds` had already torn down).

use crate::device::Device;
use crate::status_text;
use airsane_sys::*;
use std::ffi::c_void;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// Commands queued per device; a scan issues one per chunk read.
const QUEUE: usize = 32;
/// How long `start` waits for `sane_open` to answer.
///
/// Thirty seconds, not upstream's minute. `epsonscan2` opens this printer in 8.7 s on
/// a box that has already done it once — measured twice on the hardware, an unchanged
/// number, because the time is the backend's ESCI2 handshake with the printer rather
/// than anything warmable — and a whole eSCL page reaches its first byte at 18.2 s.
/// That leaves the shorter budget more than double the worst honest measurement, while
/// the backends that exceed it are the ones that never answer at all: for those the
/// wait only decides how long a phone spins and how long before the reason, rather than
/// a hang, reaches the person at the printer.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// Watchdog for a single dispatched call. Backends that never return from
/// `sane_read` are cancelled rather than holding a job open forever.
const CALL_TIMEOUT: Duration = Duration::from_secs(180);

/// A device whose worker thread is no longer reachable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerGone;

impl fmt::Display for WorkerGone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "scanner worker is no longer running")
    }
}
impl std::error::Error for WorkerGone {}

/// Anything that can go wrong between us and the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaneError {
    /// airsane-sys was built with neither `link` nor `stub`.
    NoBackend,
    /// The backend answered with a status other than GOOD.
    Sane {
        status: SANE_Status,
        message: String,
    },
    UnknownOption(String),
    BadValue(String),
    /// The worker thread is gone; its device was closed on its own thread.
    ///
    /// The string is how the process that held it ended, as far as the side that
    /// noticed can tell: `pid 26831 died of signal 11` is a backend that took
    /// its own process down, `exited with status 0` is a child that finished leaving,
    /// and an empty reason is a death this side has no view of. The three are different
    /// bugs, and on the box they arrive identically — as a request that stops being
    /// answered — which is why the distinction belongs on the error rather than in a
    /// debugger.
    Gone(String),
    /// The thread could not start, or the backend never answered.
    Io(String),
    /// A call that was given up on while the backend was still inside it.
    ///
    /// The difference from [`SaneError::Gone`] is what the process that owns the
    /// device may do next: this one has a thread parked in `sane_open` or
    /// `sane_read`, so ending the process — which is what a `SIGKILL` is — returns
    /// the USB interface to the kernel in the middle of a session and the scanner
    /// needs a power cycle before anything can open it again.
    Stuck(String),
}

impl SaneError {
    pub fn from_status(status: SANE_Status) -> SaneError {
        SaneError::Sane {
            status,
            message: status_text(status),
        }
    }

    pub fn status(&self) -> Option<SANE_Status> {
        match self {
            SaneError::Sane { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn message(&self) -> String {
        match self {
            SaneError::NoBackend => "no SANE backend available".to_string(),
            SaneError::Sane { message, .. } => message.clone(),
            SaneError::UnknownOption(n) => format!("no such option: {n}"),
            SaneError::BadValue(m) => m.clone(),
            SaneError::Gone(why) if why.is_empty() => "scanner worker gone".to_string(),
            SaneError::Gone(why) => format!("scanner worker gone ({why})"),
            SaneError::Io(m) => m.clone(),
            SaneError::Stuck(m) => m.clone(),
        }
    }

    /// The device went away: withdraw the scanner, do not retry in a loop.
    pub fn is_gone(&self) -> bool {
        match self {
            SaneError::Gone(_) => true,
            SaneError::Sane { status, .. } => status_is_gone(*status),
            _ => false,
        }
    }

    /// Paper-path problems, which eSCL reports as 409 Conflict.
    pub fn is_paper_issue(&self) -> bool {
        matches!(self.status(), Some(s) if status_is_paper_issue(s))
    }
}

impl fmt::Display for SaneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaneError::Sane { status, message } => write!(f, "SANE error {status} ({message})"),
            other => write!(f, "{}", other.message()),
        }
    }
}
impl std::error::Error for SaneError {}

impl From<WorkerGone> for SaneError {
    fn from(_: WorkerGone) -> SaneError {
        SaneError::Gone(String::new())
    }
}

/// State shared between caller threads and the worker that owns the handle.
pub(crate) struct Shared {
    /// Published so [`SaneWorker::request_cancel`] can reach the backend while
    /// `sane_read` blocks the worker. This is a mailbox, not a licence to use
    /// the handle: only `cancel` is ever called with it off-thread.
    handle: AtomicPtr<c_void>,
    /// Held across `sane_close` so a concurrent cancel either sees a live
    /// handle or sees null, never a freed one.
    cancel: Mutex<()>,
    /// Set when the caller gave up waiting for `sane_open`, so the thread
    /// closes the device it eventually gets instead of leaking it.
    abort: AtomicBool,
}

impl Shared {
    pub(crate) fn new() -> Shared {
        Shared {
            handle: AtomicPtr::new(std::ptr::null_mut()),
            cancel: Mutex::new(()),
            abort: AtomicBool::new(false),
        }
    }

    pub(crate) fn set_handle(&self, h: SANE_Handle) {
        self.handle.store(h.0, Ordering::SeqCst);
    }

    pub(crate) fn clear_handle(&self) {
        self.handle.store(std::ptr::null_mut(), Ordering::SeqCst);
    }

    fn handle(&self) -> Option<SANE_Handle> {
        let p = self.handle.load(Ordering::SeqCst);
        (!p.is_null()).then_some(SANE_Handle(p))
    }

    pub(crate) fn lock_cancel(&self) -> MutexGuard<'_, ()> {
        self.cancel.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn abort(&self) {
        self.abort.store(true, Ordering::SeqCst);
    }

    pub(crate) fn aborted(&self) -> bool {
        self.abort.load(Ordering::SeqCst)
    }
}

type Job = Box<dyn FnOnce(&mut Device) + Send + 'static>;

enum Cmd {
    Job(Job),
    Close,
}

/// One device's worker thread. `Send + Sync` because callers only ever touch
/// the channel and the cancel mailbox; the [`Device`] stays on its thread.
pub struct SaneWorker {
    name: String,
    tx: SyncSender<Cmd>,
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// Set the first time a call is given up on while the backend still has it. A
    /// worker that has wedged once is not trusted to answer the next request either,
    /// and the process that owns it has to know that the thread inside `sane_read` is
    /// still there.
    wedged: AtomicBool,
}

impl SaneWorker {
    /// Open `name` on a dedicated thread and wait for the outcome.
    pub fn start(name: &str) -> Result<SaneWorker, SaneError> {
        let shared = Arc::new(Shared::new());
        let (tx, rx) = mpsc::sync_channel::<Cmd>(QUEUE);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), SaneError>>();
        let thread_shared = shared.clone();
        let thread_device = name.to_string();
        let worker_name = name.to_string();

        let handle = std::thread::Builder::new()
            .name(format!("sane:{name}"))
            .spawn(move || {
                let mut dev = match Device::open(&thread_device, thread_shared.clone()) {
                    Ok(dev) => {
                        let _ = ready_tx.send(Ok(()));
                        dev
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // The caller walked away from a wedged sane_open; dropping dev
                // here closes it on this thread, which is the only safe place.
                if !thread_shared.aborted() {
                    while let Ok(cmd) = rx.recv() {
                        match cmd {
                            Cmd::Job(f) => f(&mut dev),
                            Cmd::Close => break,
                        }
                    }
                }
                dev.close();
            })
            .map_err(|e| {
                SaneError::Io(format!(
                    "cannot start scanner thread for {worker_name}: {e}"
                ))
            })?;

        match ready_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Ok(SaneWorker {
                name: worker_name,
                tx,
                shared,
                thread: Mutex::new(Some(handle)),
                wedged: AtomicBool::new(false),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                // Usually a USB device that vanished mid-open, or a backend sitting in
                // `sane_open` on a channel the printer has stopped answering. Either
                // way the thread is still in there, and the process that owns it must
                // not be treated as one that has given the device back.
                shared.abort();
                Err(SaneError::Stuck(format!(
                    "no answer from the backend {}s after it was asked to open {worker_name}",
                    OPEN_TIMEOUT.as_secs()
                )))
            }
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// A dead thread means the device is unusable: withdraw the scanner rather
    /// than retrying it.
    pub fn is_alive(&self) -> bool {
        let guard = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            Some(h) => !h.is_finished(),
            None => false,
        }
    }

    /// Run `f` on the device thread and wait for its result.
    pub fn call<T>(
        &self,
        f: impl FnOnce(&mut Device) -> T + Send + 'static,
    ) -> Result<T, WorkerGone>
    where
        T: Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::channel();
        let mut job = Some(Cmd::Job(Box::new(move |dev: &mut Device| {
            let _ = reply_tx.send(f(dev));
        })));
        // SyncSender::send would block indefinitely on a backend wedged inside
        // sane_read with a full queue, so bounded retries instead.
        let deadline = std::time::Instant::now() + SEND_TIMEOUT;
        loop {
            let Some(cmd) = job.take() else { break };
            match self.tx.try_send(cmd) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Disconnected(_)) => return Err(WorkerGone),
                Err(mpsc::TrySendError::Full(cmd)) if std::time::Instant::now() < deadline => {
                    job = Some(cmd);
                    std::thread::sleep(Duration::from_millis(5));
                }
                // The queue is full because the worker has not come back from the call
                // in front of this one, which is the wedged backend, not a slow client.
                Err(mpsc::TrySendError::Full(_)) => {
                    self.wedged.store(true, Ordering::SeqCst);
                    return Err(WorkerGone);
                }
            }
        }
        match reply_rx.recv_timeout(CALL_TIMEOUT) {
            Ok(v) => Ok(v),
            // Disconnected: the worker panicked, and Device::drop ran during
            // unwinding.
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(WorkerGone),
            // Timeout: the backend is wedged. The cancel is worth sending — a backend
            // that comes back from it closes the device on its own thread — but it is
            // not a promise, and the caller has to be told the thread is still in there.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.wedged.store(true, Ordering::SeqCst);
                self.request_cancel();
                Err(WorkerGone)
            }
        }
    }

    /// [`call`](Self::call) with a dead worker folded into [`SaneError::Gone`], and a
    /// wedged one into [`SaneError::Stuck`] — which is the difference the process on
    /// the other end of the pipe acts on.
    pub fn query<T>(
        &self,
        f: impl FnOnce(&mut Device) -> Result<T, SaneError> + Send + 'static,
    ) -> Result<T, SaneError>
    where
        T: Send + 'static,
    {
        match self.call(f) {
            Ok(v) => v,
            Err(WorkerGone) if self.wedged.load(Ordering::SeqCst) => Err(SaneError::Stuck(format!(
                "{name}: the backend had not come back {}s after it was asked",
                CALL_TIMEOUT.as_secs(),
                name = self.name
            ))),
            Err(WorkerGone) => Err(SaneError::Gone(String::new())),
        }
    }

    pub fn options(&self) -> Result<Vec<crate::OptionDescriptor>, SaneError> {
        self.query(|d| Ok(d.options().to_vec()))
    }

    pub fn help(&self) -> Result<String, SaneError> {
        self.query(|d| Ok(d.help()))
    }

    pub fn get(&self, name: &str) -> Result<crate::Value, SaneError> {
        let name = name.to_string();
        self.query(move |d| d.get(&name))
    }

    /// The `SANE_Info` word the backend answers with, so a caller can tell a
    /// reload from a no-op without a second request.
    pub fn set(&self, name: &str, value: crate::Value) -> Result<SANE_Int, SaneError> {
        let name = name.to_string();
        self.query(move |d| d.set(&name, value))
    }

    pub fn button(&self, name: &str) -> Result<(), SaneError> {
        let name = name.to_string();
        self.query(move |d| d.button(&name))
    }

    pub fn parameters(&self) -> Result<SANE_Parameters, SaneError> {
        self.query(|d| d.parameters())
    }

    pub fn start_scan(&self) -> Result<SANE_Parameters, SaneError> {
        self.query(|d| d.start())
    }

    /// `sane_read` up to `want` bytes; `SANE_STATUS_EOF` ends the frame.
    pub fn read(&self, want: usize) -> Result<(Vec<SANE_Byte>, SANE_Status), SaneError> {
        self.query(move |d| d.read(want))
    }

    /// Unblock a pending `sane_read`. This is the one SANE entry point called
    /// off the worker thread, which the API sanctions for exactly this case;
    /// the stream is finished and the device is closed by its own worker.
    pub fn request_cancel(&self) {
        let Some(ops) = ops() else { return };
        let _guard = self.shared.lock_cancel();
        if let Some(h) = self.shared.handle() {
            unsafe { (ops.cancel)(h) };
        }
    }

    /// Ask the worker to close the device and wait for it to finish.
    pub fn shutdown(&self) {
        let _ = self.tx.try_send(Cmd::Close);
        let joined = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map(|h| h.join());
        // Some(Err(_)) is a panicking worker: unwinding already ran
        // Device::drop, so the handle was still closed on its own thread.
        //
        // On stderr rather than through a logging framework: this runs in the device
        // child, whose stderr is the daemon's, which is the journal. A subscriber nobody
        // installs would swallow the one line that says a backend took a thread with it.
        if let Some(Err(_)) = joined {
            eprintln!("airsand: {}: the worker thread panicked", self.name);
        }
    }
}

/// Closing the sender is the shutdown signal: the worker's `recv` fails, it
/// leaves the loop and drops the device itself. No joining here — dropping a
/// scanner from the list must not block the caller on a wedged device.
impl Drop for SaneWorker {
    fn drop(&mut self) {
        let _ = self.tx.try_send(Cmd::Close);
        self.shared.abort();
        // Deliberately detached. `shutdown` joins when a caller wants to wait.
        if let Ok(mut g) = self.thread.lock() {
            let _ = g.take();
        }
    }
}

const SEND_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_classify_for_http() {
        let io = SaneError::from_status(SANE_STATUS_IO_ERROR);
        assert!(io.is_gone());
        assert!(!io.is_paper_issue());
        assert_eq!(io.status(), Some(SANE_STATUS_IO_ERROR));

        let jam = SaneError::from_status(SANE_STATUS_JAMMED);
        assert!(jam.is_paper_issue());
        assert!(!jam.is_gone());

        assert!(SaneError::Gone(String::new()).is_gone());
        assert!(SaneError::Gone("pid 9 died of signal 11".into()).is_gone());
        assert!(!SaneError::BadValue("x".into()).is_gone());
        assert!(SaneError::from(WorkerGone).is_gone());
        // The reason belongs in the sentence, because it is the only part that tells a
        // crash apart from a child that finished leaving.
        assert_eq!(SaneError::Gone(String::new()).to_string(), "scanner worker gone");
        assert_eq!(
            SaneError::Gone("pid 9 died of signal 11".into()).to_string(),
            "scanner worker gone (pid 9 died of signal 11)"
        );
    }

    #[test]
    fn shared_handle_mailbox() {
        let s = Shared::new();
        assert!(s.handle().is_none());
        s.set_handle(SANE_Handle(0x1234 as *mut c_void));
        assert_eq!(s.handle().map(|h| h.0 as usize), Some(0x1234));
        s.clear_handle();
        assert!(s.handle().is_none());
        assert!(!s.aborted());
        s.abort();
        assert!(s.aborted());
    }

    #[test]
    fn no_backend_is_reported_not_panicked() {
        // With neither `link` nor `stub` compiled in, ops() is None and every
        // entry point must fail cleanly.
        if ops().is_none() {
            assert!(Device::open("nothing", Arc::new(Shared::new())).is_err());
            assert!(SaneWorker::start("nothing").is_err());
        }
    }
}
