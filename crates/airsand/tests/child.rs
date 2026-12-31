//! The process boundary, against the stub backend: no hardware and no root, but a
//! real `exec` and a real socket pair.
//!
//! This is where the claim that a backend can only hurt itself gets tested. The
//! daemon's own process never appears here — every call goes to the child.

#![cfg(all(unix, feature = "stub"))]

use airsane_sane::{
    sys::{SANE_STATUS_EOF, SANE_STATUS_INVAL},
    Constraint, Kind, Proxy, SaneError, Value,
};
use std::path::Path;
use std::time::{Duration, Instant};

const AIRSAND: &str = env!("CARGO_BIN_EXE_airsand");
const FLAT: &str = "stub:flat";
const ADF: &str = "stub:adf";

fn open(device: &str) -> Proxy {
    Proxy::with_program(Path::new(AIRSAND), device).expect("the child starts")
}

/// Has the child really gone? A reply read from the socket buffer is not evidence
/// of that: a child that has said its last word is still on its way out, and on a
/// slow armv7 the assertion would sometimes lose that race.
fn gone(proxy: &Proxy) -> bool {
    for _ in 0..100 {
        if !proxy.is_alive() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Every number a client is offered comes through here, so the descriptors have to
/// arrive with their constraints intact — a lost `quant` is an empty resolution
/// list on Windows, and nothing else would say so.
#[test]
fn the_child_reads_the_option_model() {
    let proxy = open(FLAT);
    let options = proxy.options().expect("the stub answers");
    let names: Vec<&str> = options.iter().map(|o| o.name.as_str()).collect();
    assert!(names.contains(&"mode"), "{names:?}");
    assert!(names.contains(&"resolution"), "{names:?}");

    let mode = options.iter().find(|o| o.name == "mode").unwrap();
    match &mode.constraint {
        Constraint::Strings(values) => assert!(!values.is_empty(), "{mode:?}"),
        other => panic!("mode answered {other:?}"),
    }
    let resolution = options.iter().find(|o| o.name == "resolution").unwrap();
    assert_eq!(resolution.kind, Kind::Int);
    assert!(
        matches!(resolution.constraint, Constraint::Range { .. }),
        "{resolution:?}"
    );
    assert!(proxy.is_alive());
}

/// The current values are part of the model: geometry in `PIXEL` units only means
/// something once the resolution in effect is known.
#[test]
fn values_survive_the_trip_in_both_directions() {
    let proxy = open(FLAT);
    proxy.set("mode", Value::Str("Gray".into())).unwrap();
    proxy.set("resolution", Value::Int(150)).unwrap();
    assert_eq!(proxy.get("mode").unwrap(), Value::Str("Gray".into()));
    assert_eq!(proxy.get("resolution").unwrap(), Value::Int(150));

    // A value of the wrong kind is refused by the backend, and the refusal is the
    // answer the caller needs — not a dead pipe.
    let wrong = proxy.set("resolution", Value::Str("wide".into())).unwrap_err();
    assert!(
        matches!(wrong, SaneError::Sane { .. } | SaneError::BadValue(_)),
        "{wrong:?}"
    );
    assert!(proxy.is_alive(), "a rejected value must not cost the device");
    assert_eq!(proxy.get("resolution").unwrap(), Value::Int(150));
}

/// One page, across two sockets: the announced length arrives on the control
/// stream and the raster on the other, and they have to be put back together
/// without losing or duplicating a line.
#[test]
fn a_frame_streams_over_to_the_last_byte() {
    let proxy = open(FLAT);
    proxy.set("mode", Value::Str("Gray".into())).unwrap();
    proxy.set("resolution", Value::Int(75)).unwrap();
    let params = proxy.start_scan().expect("the stub starts a scan");
    assert!(params.pixels_per_line > 0, "{params:?}");

    let mut total = 0usize;
    let mut reads = 0usize;
    loop {
        let (bytes, status) = proxy.read(16 * 1024).unwrap();
        assert!(bytes.len() <= 16 * 1024, "the child sent more than was asked");
        total += bytes.len();
        reads += 1;
        // Getting out of this loop is the assertion that the page ended: the only
        // `break` is the one on EOF.
        assert!(reads < 4096, "the backend never ended the page");
        if status == SANE_STATUS_EOF {
            break;
        }
    }
    assert!(total > 0, "an empty page is not a scan");
    if params.bytes_per_line > 0 && params.lines > 0 {
        // The stub answers a request in whole lines, so the page cannot exceed
        // what the geometry describes.
        assert!(
            total <= (params.bytes_per_line * params.lines) as usize,
            "{total} bytes across {reads} reads for a {}x{} page at {} bytes/line",
            params.pixels_per_line,
            params.lines,
            params.bytes_per_line
        );
    }
    // Asking again after the page ended is an error or nothing, never a hang.
    match proxy.read(1024) {
        Ok((bytes, _)) => assert!(bytes.is_empty(), "{} bytes after EOF", bytes.len()),
        Err(_) => {}
    }
}

/// A device two jobs want at once has to fail in a way the caller can act on, and
/// the loser must not take the winner's process with it.
#[test]
fn a_device_held_by_one_child_leaves_the_other_alone() {
    let first = open(FLAT);
    let second = open(FLAT);
    match second.options() {
        // The stub refuses a second open of the same device. If that ever changes,
        // both answers are usable; what is not allowed is losing the first child.
        Ok(_) => {}
        Err(e) => {
            assert!(!e.is_gone(), "a busy device is not a dead child: {e}");
            assert!(first.is_alive(), "the loser took the winner down");
            assert!(first.options().is_ok());
        }
    }
    drop(second);
    assert!(first.options().is_ok(), "closing one child freed the device");
}

/// A device that cannot be opened says so before it exits, so the daemon logs the
/// backend's own refusal rather than the name of a dead process. This is the
/// unplugged-cable case. Both answers withdraw the scanner, so what the test has to
/// pin is that the *reason* survived, which `is_gone` cannot tell apart.
#[test]
fn a_child_that_cannot_open_the_device_says_why() {
    let proxy = open("stub:missing");
    let err = proxy.options().unwrap_err();
    assert!(
        matches!(&err, SaneError::Sane { status, .. } if *status == SANE_STATUS_INVAL),
        "an absent device answered {err:?} instead of the backend's refusal"
    );
    assert!(err.is_gone(), "a device that will not open is withdrawn");
    assert!(gone(&proxy), "the child reported and left");
}

/// `SIGKILL` is what an aborting backend amounts to. The proxy has to notice on a
/// later call, say `Gone`, and a replacement child has to open the same device.
#[test]
fn killing_the_child_costs_the_device_and_nothing_else() {
    let proxy = open(ADF);
    assert!(proxy.options().is_ok());
    let pid = proxy.pid().expect("a child process");
    // The signal is ours to send here and nowhere else: this is the rehearsal for a
    // backend sending it to itself.
    let status = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .expect("kill");
    assert!(status.success(), "kill {pid} failed");

    // The proxy learns from the socket rather than from the process table, so a
    // single call may still be answered from what the child wrote before it died.
    let mut err = None;
    for _ in 0..50 {
        match proxy.options() {
            Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    let err = err.expect("a killed child stops answering eventually");
    assert!(err.is_gone(), "{err}");
    assert!(gone(&proxy), "the killed child was never reaped");

    let replacement = open(ADF);
    assert!(replacement.options().is_ok(), "the device stayed locked");
}

/// Nothing may outlive the daemon: an orphan holding the USB device makes every
/// later scan fail as a busy backend, which reads exactly like a crash.
#[test]
fn a_dropped_proxy_leaves_no_process_behind() {
    let proxy = open(FLAT);
    let pid = proxy.pid().unwrap();
    drop(proxy);
    for _ in 0..100 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the child {pid} outlived the proxy that owned it");
}

/// A child that pays no attention to its goodbye is what a backend stuck in a driver
/// amounts to from here, and the two things that have to be true about it are opposite:
/// nobody may wait for it, and it must not survive.
///
/// `dd` behind a shell script is the stand-in because it never reads its stdin — so it
/// never notices the `Close` — and because it fills the 64 KiB raster pipe within a few
/// blocks and blocks in `write` afterwards. Blocked, it is stuck in the kernel with the
/// descriptors it was given, which is precisely the state a `SIGKILL` is the answer to:
/// having taken no request, it has nothing of the device's in hand, and the next test
/// is about the child that does.
///
/// A script rather than `dd` itself: the proxy hands every child an argument no program
/// of its own would accept, and a stand-in that exits over that would leave this test
/// passing while it proved nothing — the process would be gone whether or not we killed
/// it. Hence the check that it was still there when the goodbye was asked for.
#[test]
fn a_child_that_ignores_its_goodbye_is_stopped_without_anybody_waiting_for_it() {
    use std::os::unix::fs::PermissionsExt;

    // A name per attempt rather than per process: the box has answered the exec of a
    // file written a moment earlier with `Text file busy`, and a stand-in that cannot
    // start is a test that did not run. Nothing about the assertion depends on which
    // file was execed, so the start is retried and the fresh file is what the retry
    // needs — the old one is what the kernel was busy with.
    let mut started = None;
    let mut refusal = String::from("the stand-in never ran");
    for attempt in 0..5 {
        let path = std::env::temp_dir()
            .join(format!("airsand-stubborn-{}-{attempt}", std::process::id()));
        std::fs::write(&path, "#!/bin/sh\nexec dd if=/dev/zero bs=65536\n").unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        match Proxy::with_program(&path, FLAT) {
            Ok(proxy) => {
                started = Some((proxy, path));
                break;
            }
            Err(e) => {
                refusal = e.to_string();
                let _ = std::fs::remove_file(&path);
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let (proxy, stubborn) = started.unwrap_or_else(|| panic!("the process starts: {refusal}"));
    let pid = proxy.pid().unwrap();
    assert!(proxy.is_alive(), "{stubborn:?} was gone before it was told to leave");

    // The budget is the goodbye the proxy would give a real backend, shortened only so
    // the test is not five seconds long; what matters is that the caller does not pay
    // it. A job's drop happens on the thread that has just answered a client.
    let asked = Instant::now();
    proxy.leave(Duration::from_millis(300));
    let waited = asked.elapsed();
    assert!(
        waited < Duration::from_secs(2),
        "the goodbye was waited out on the caller's thread: {waited:?}"
    );

    // Nothing closed the child's sockets here — the proxy is still alive — so if the
    // process goes, it went because the deadline ran out and it was killed.
    let until = Instant::now() + Duration::from_secs(5);
    let gone = loop {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            break true;
        }
        if Instant::now() >= until {
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = std::fs::remove_file(&stubborn);
    assert!(gone, "the child {pid} ignored its goodbye and is still holding the device");
}

/// The other half of that: a child with a request of ours still in it is a backend
/// inside `sane_open` or `sane_read`, and ending it there hands the USB interface back
/// to the kernel in the middle of a session — which is how a scanner comes out of this
/// needing a power cycle before anything can open it again. So the goodbye waits.
///
/// The stand-in is `sleep` rather than `dd` because the two differ in exactly the way
/// the rule does: `dd` is blocked in the kernel having never read a request, while
/// `sleep` leaves the request this test sends unanswered, which is what the proxy has
/// to know about. If the stand-in answered, the test would pass with nothing in flight,
/// so the reply is waited for and demanded not to come.
#[test]
fn a_child_that_has_a_request_in_it_is_not_killed_by_its_goodbye() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    let mut started = None;
    for attempt in 0..5 {
        let path =
            std::env::temp_dir().join(format!("airsand-in-flight-{}-{attempt}", std::process::id()));
        std::fs::write(&path, "#!/bin/sh\nexec sleep 120\n").unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        match Proxy::with_program(&path, FLAT) {
            Ok(proxy) => {
                started = Some((Arc::new(proxy), path));
                break;
            }
            Err(_) => {
                let _ = std::fs::remove_file(&path);
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let (proxy, asleep) = started.expect("the stand-in runs");
    let pid = proxy.pid().unwrap();

    // A thread of its own because the call is the thing that parks, and the parked
    // thread is left parked: the test binary exits, the kernel reaps it.
    let (tx, rx) = std::sync::mpsc::channel();
    let asking = Arc::clone(&proxy);
    std::thread::spawn(move || {
        let _ = tx.send(asking.options());
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "the stand-in answered, so no request was in flight to protect"
    );

    // The budget a healthy goodbye takes, shortened so the test is not half a minute
    // long. What is being asked is whether the deadline is the child's state or the
    // clock: a child in a call gets the wait, not the deadline.
    proxy.leave(Duration::from_millis(300));
    std::thread::sleep(Duration::from_millis(1500));
    let pid_arg = pid.to_string();
    let alive = std::process::Command::new("kill")
        .arg("-0")
        .arg(&pid_arg)
        .status()
        .expect("kill -0 is available")
        .success();

    // The child is left running on purpose by the code under test, so stopping it is
    // this test's own tidying, and the only place it happens.
    let _ = std::process::Command::new("kill").arg(pid.to_string()).status();
    let _ = std::fs::remove_file(&asleep);
    assert!(
        alive,
        "the child {pid} was killed although it had our request in it"
    );
}

/// The raster socket is the child's to write and the daemon's to stop reading —
/// which is what a client that hangs up mid-page amounts to. The child has to
/// notice, abandon the page, and stay usable.
#[test]
fn a_cancel_mid_page_leaves_the_child_serving() {
    let proxy = open(ADF);
    proxy.set("mode", Value::Str("Gray".into())).unwrap();
    proxy.start_scan().unwrap();
    let (bytes, _) = proxy.read(16 * 1024).unwrap();
    assert!(!bytes.is_empty());

    // Fire and forget, like the worker's. Whatever the abandoned read eventually
    // answers with, the process has to survive it.
    proxy.request_cancel();
    let _ = proxy.read(16 * 1024);
    assert!(proxy.is_alive(), "a cancelled scan cost the process");
    assert!(proxy.options().is_ok(), "the child stopped answering requests");
}

/// A dead child is the failure every layer of this daemon flattens, and on the box the
/// two shapes arrive identically — a request that simply stops being answered — while
/// meaning unrelated things. A child that died of a signal is a backend that took its own
/// address space down, which is the bug this daemon exists to contain; a child that
/// exited quietly is a session that ended, which is nobody's bug. `waitpid` is the only
/// witness, and the answer belongs on the error rather than in a debugger.
#[test]
fn a_child_that_dies_names_the_way_it_died() {
    use std::os::unix::fs::PermissionsExt;

    for (index, (script, want)) in [
        ("#!/bin/sh\nexit 3\n", "exited with status 3"),
        ("#!/bin/sh\nkill -TERM $$\n", "died of signal 15"),
    ]
    .into_iter()
    .enumerate()
    {
        let path = std::env::temp_dir().join(format!(
            "airsand-dead-{}-{index}",
            std::process::id()
        ));
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        let proxy = Proxy::with_program(&path, FLAT).expect("the stand-in runs");
        let err = proxy
            .options()
            .expect_err("a child that is gone cannot answer");
        let _ = std::fs::remove_file(&path);
        match &err {
            SaneError::Gone(why) => assert!(!why.is_empty(), "{err} says nothing about the child"),
            other => panic!("a dead child did not fail as gone: {other:?}"),
        }
        assert!(
            err.to_string().contains(want),
            "{err} does not say {want:?}"
        );
    }
}
