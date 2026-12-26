//! The scanner's half of the boundary.
//!
//! This is the only process that links libsane, so it is the only one a backend
//! can take down. What it holds is one [`crate::SaneWorker`] and therefore one
//! device, which is what keeps the thread rule intact: the handle is opened, used
//! and closed on the worker's own thread, and the only thing another thread may
//! do with it is `sane_cancel`.
//!
//! Two threads here, plus the one inside the worker that owns the handle. The
//! request loop answers the daemon; a second thread reads the control socket
//! because a `Cancel` has to be noticed *while* the first is stuck in
//! `sane_read`, which is the whole reason the SANE API allows a cross-thread
//! cancel. That second thread also notices the daemon going away: a parent that
//! is killed leaves EOF there, and a child that kept running would hold the
//! scanner against every other device.
//!
//! Nothing but raster goes to stdout and nothing but panics to stderr, so a
//! backend that dies loudly still reaches the journal.

use crate::wire::{Rep, Req};
use crate::SaneWorker;
use std::io::{self, Write};
use std::os::unix::io::FromRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;

/// `airsand --sane-child=DEVICE`.
///
/// The daemon installs the two sockets as stdin and stdout rather than as extra
/// descriptors: `Stdio` is the one path that guarantees a descriptor survives
/// `exec`, and there is then no argument to get wrong.
pub fn child_main(device: &str) -> i32 {
    // Both were sockets a moment ago, and nothing else in this process reads
    // stdin or writes stdout.
    let mut control = unsafe { UnixStream::from_raw_fd(0) };
    let pixels = unsafe { UnixStream::from_raw_fd(1) };
    match serve(device, &mut control, pixels) {
        Ok(()) => 0,
        Err(e) => {
            // Reached only when the socket itself is unusable: the parent is
            // already gone, so this line is for whoever is watching the journal.
            eprintln!("airsand: {device}: {e}");
            1
        }
    }
}

/// Serve `device` until the daemon stops asking.
fn serve(device: &str, control: &mut UnixStream, mut pixels: UnixStream) -> io::Result<()> {
    let worker = match SaneWorker::start(device) {
        Ok(worker) => Arc::new(worker),
        Err(e) => {
            // Last words. A parent that finds a frame before EOF learns *why* the
            // device is unusable instead of naming an anonymous dead process, and
            // the socket buffer keeps the frame readable across the exit. The same
            // words go to stderr because the frame is the parent's to read, and a
            // parent that reaches an ended stream instead has thrown the only reason
            // this process had.
            eprintln!("airsand: {device}: {e}");
            let _ = Rep::Error(e).send(control);
            return Ok(());
        }
    };

    let (tx, rx) = mpsc::channel::<Req>();
    let mut reader = control.try_clone()?;
    let listener_worker = Arc::clone(&worker);
    let listener_device = device.to_string();
    // The request loop ends when this thread drops `tx`, which happens on every
    // path out of the closure.
    //
    // The closure's answer is *why* it stopped, and it is the only witness there is:
    // a child that leaves without answering leaves the parent reading an ended stream,
    // and from there "the daemon closed the socket", "the request made no sense" and
    // "the daemon asked for the device back" are one EOF. On the box the second job
    // after a page went 450ms from exec to exit 0 — too short to have reached
    // `sane_open` — so which of the three it was is the whole question.
    let listener = thread::Builder::new()
        .name("sane:listen".into())
        .spawn(move || {
            loop {
                match Req::recv(&mut reader) {
                    // The daemon exited, or the stream stopped making sense. Either
                    // way: unstick the backend and let the worker thread close the
                    // device on the thread that opened it.
                    Ok(None) => return "the daemon closed the request socket",
                    Err(e) => {
                        eprintln!("airsand: {listener_device}: {e}");
                        return "a request this child could not read arrived";
                    }
                    Ok(Some(Req::Cancel)) => listener_worker.request_cancel(),
                    Ok(Some(Req::Close)) => {
                        listener_worker.request_cancel();
                        return "the daemon asked for the device back";
                    }
                    Ok(Some(req)) => {
                        if tx.send(req).is_err() {
                            return "the request loop had already ended";
                        }
                    }
                }
            }
        })?;

    let mut served = 0usize;
    while let Ok(req) = rx.recv() {
        served += 1;
        let sent = match req {
            Req::Options => match worker.options() {
                Ok(options) => Rep::Options(options).send(control),
                Err(e) => Rep::Error(e).send(control),
            },
            Req::Get { name } => match worker.get(&name) {
                Ok(value) => Rep::Value(value).send(control),
                Err(e) => Rep::Error(e).send(control),
            },
            Req::Set { name, value } => match worker.set(&name, value) {
                Ok(info) => Rep::Set { info }.send(control),
                Err(e) => Rep::Error(e).send(control),
            },
            Req::Button { name } => match worker.button(&name) {
                Ok(()) => Rep::Done.send(control),
                Err(e) => Rep::Error(e).send(control),
            },
            Req::Parameters => match worker.parameters() {
                Ok(params) => Rep::Parameters(params).send(control),
                Err(e) => Rep::Error(e).send(control),
            },
            Req::Start => match worker.start_scan() {
                Ok(params) => Rep::Parameters(params).send(control),
                Err(e) => Rep::Error(e).send(control),
            },
            Req::Read { want } => match worker.read(want as usize) {
                Ok((bytes, status)) => {
                    // The frame first, then the bytes. Reversing them wedges the
                    // pair on any page larger than the socket buffer: the parent
                    // would wait for a length the child cannot send until the
                    // parent reads.
                    let announced = Rep::Read {
                        len: bytes.len() as u32,
                        status,
                    };
                    if announced.send(control).is_err() {
                        break;
                    }
                    if pixels.write_all(&bytes).is_err() {
                        // Nobody is left to take the rest of the page. Release the
                        // device for the next job, which is a reason to cancel and
                        // not a reason to exit: the daemon is still there.
                        worker.request_cancel();
                    }
                    continue;
                }
                Err(e) => Rep::Error(e).send(control),
            },
            // The listener answers these itself; it is the only thread that can
            // be awake while a read is blocked.
            Req::Cancel | Req::Close => continue,
        };
        // A write failure means the daemon stopped listening, and an answer it
        // never reads is not worth chasing.
        if sent.is_err() {
            break;
        }
    }

    worker.shutdown();
    // The listener either saw EOF or was told to stop. Joining keeps a wedged
    // backend from outliving the process meant to contain it.
    let why = listener.join().unwrap_or("the listener thread died");
    // Only when this child never answered anything: that is the case the parent can
    // only report as an ended stream, and the line above or this one is what turns it
    // into a sequence anyone can read in the journal.
    if served == 0 {
        eprintln!("airsand: {device}: leaving after {why} without answering a request");
    }
    Ok(())
}

/// `airsand --sane-probe=local|all`: what the backend is and what it reports.
///
/// One question, one answer, then this process is gone. It exists so that the
/// daemon never maps the library: `sane_get_devices` is where a backend that lost
/// its USB device on the way in has been seen to die, and the device list is not
/// worth an address space that is answering the LAN.
pub fn child_probe_main(local_only: bool) -> i32 {
    let mut out = unsafe { UnixStream::from_raw_fd(1) };
    let probe = crate::probe_here(local_only);
    let rep = Rep::Probe {
        version: probe.version,
        reason: probe.reason,
        devices: probe.devices,
    };
    // Into the socket buffer, so a parent that reads after our exit still finds it.
    if rep.send(&mut out).is_err() {
        return 1;
    }
    0
}
