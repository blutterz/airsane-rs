//! The device going away underneath a scan, against the stub: the failure the
//! whole project exists for.
//!
//! Upstream loses the cable, or `epsonds` frees a handle on the wrong thread, and
//! the daemon takes the house down with it. Here the same loss arrives twice — as
//! an I/O error in the middle of a page, and as a backend that only lets go when
//! it is cancelled — and each time the answers have to be a job that says it is
//! finished, a scanner that still answers its status, and a next scan that works.
//! The third case is not a crash at all but the quieter one beside it: a ticket
//! someone took and never came back for, which must not hold the scanner forever.
//! And because a scan on real glass takes eighteen seconds, the last case is the
//! page's own Stop button: the wait ending when the person says it does, rather
//! than when the backend finally lets go.

#![cfg(all(unix, feature = "stub"))]

use airsane_escl::http::Method;
use airsane_escl::{Config, Model, Request, Server};
use airsane_sane::{DeviceInfo, Proxy};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const AIRSAND: &str = env!("CARGO_BIN_EXE_airsand");
const FLAT: &str = "stub:flat";

/// The stub reads its fault injection from the environment at startup, and a child
/// takes the environment it is spawned with. Every test here therefore owns the
/// process environment for as long as it runs: two of them setting different
/// faults at once would each see the other's.
static ENV: Mutex<()> = Mutex::new(());

fn guard() -> std::sync::MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

fn fault(name: &str, value: Option<&str>) {
    match value {
        Some(v) => std::env::set_var(name, v),
        None => std::env::remove_var(name),
    }
}

/// A daemon holding the stub flatbed, with the timeout a job gets before the
/// device it took is given back. The real one is minutes; a test cannot wait.
fn server_with(timeout: Duration) -> Server {
    let proxy = Proxy::with_program(Path::new(AIRSAND), FLAT).expect("the stub child starts");
    let options = proxy.options().expect("the stub answers");
    let model = Model::new(
        DeviceInfo {
            name: FLAT.into(),
            vendor: "STUB".into(),
            model: "STUB FLATBED".into(),
            stype: "flatbed scanner".into(),
        },
        options,
    );
    proxy.shutdown();
    let config = Config {
        port: 0,
        base_path: String::new(),
        hostname: "stub".into(),
        webinterface: false,
        icon: None,
        options: airsane_config::OptionsFile::empty(),
        job_timeout: timeout,
        mdns_secure: false,
        gate: None,
        client_dir: None,
        spool: None,
        keep: Default::default(),
        ocr: None,
    };
    let (server, skipped) =
        Server::with_program(&config, vec![model], Some(PathBuf::from(AIRSAND)));
    assert!(skipped.is_empty(), "{skipped:?}");
    server
}

fn server() -> Server {
    server_with(Duration::from_secs(120))
}

fn ticket() -> String {
    "<ScanSettings><pwg:ScanResolution>150</pwg:ScanResolution>\
     <x:DocumentFormat>image/jpeg</x:DocumentFormat>\
     <x:ColorMode>Gray</x:ColorMode>\
     <x:ContentRegionUnits>escl:ThreeHundredthsOfInches</x:ContentRegionUnits>\
     <x:Width>150</x:Width><x:Height>150</x:Height></ScanSettings>"
        .to_string()
}

fn post(server: &Server) -> String {
    let created = server.handle(&Request::new(
        Method::Post,
        "/eSCL/ScanJobs",
        ticket().into_bytes(),
    ));
    assert_eq!(created.status, 201, "a ticket was refused");
    created.location.expect("a job URI")
}

fn next(server: &Server, location: &str) -> airsane_escl::Response {
    server.handle(&Request::new(
        Method::Get,
        format!("{location}/NextDocument"),
        Vec::new(),
    ))
}

fn state(server: &Server) -> String {
    let mut status = server.handle(&Request::new(
        Method::Get,
        "/eSCL/ScannerStatus",
        Vec::new(),
    ));
    String::from_utf8_lossy(&status.drain().expect("status has a body")).into_owned()
}

/// The cable comes out while a page is being read.
///
/// What the daemon must not do is carry on pretending: the page cannot be
/// finished, the job has to stop offering one, and the next scan must work.
#[test]
fn a_device_lost_mid_page_costs_that_page_and_nothing_else() {
    let _env = guard();
    let server = server();

    // Two lines, then the backend stops answering. At 150 dpi grey the stub gives
    // one line per read, so this is a page that ends in the middle of itself.
    fault("STUB_DISCONNECT_AFTER", Some("2"));
    let location = post(&server);
    let mut page = next(&server, &location);
    assert_eq!(page.status, 200, "the page was promised before it failed");
    let err = page
        .drain()
        .expect_err("a device that vanished mid-page cannot hand out a whole JPEG");
    assert!(
        err.to_string().contains(FLAT),
        "the failure must name the device: {err}"
    );
    fault("STUB_DISCONNECT_AFTER", None);

    // Asking again finds a job with nothing left in it, not a 503 that invites the
    // client to poll a dead scan forever.
    assert_eq!(next(&server, &location).status, 404);
    let idle = state(&server);
    assert!(idle.contains("<pwg:State>Idle</pwg:State>"), "{idle}");
    assert_eq!(
        server
            .handle(&Request::new(Method::Delete, &location, Vec::new()))
            .status,
        200
    );

    // And the scanner is still a scanner.
    let location = post(&server);
    let mut page = next(&server, &location);
    let bytes = page
        .drain()
        .expect("the lost device did not take the next scan with it");
    assert!(
        bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]),
        "the recovery scan was not a JPEG: {} bytes",
        bytes.len()
    );
}

/// A backend stuck in `sane_read`, which is the shape of a hang — and of the
/// `epsonds` state machine that stops feeding.
///
/// The daemon has to answer its other endpoints while one connection waits, and
/// the cancel has to reach the stuck read from another thread. The stub holds out
/// for five seconds without one, so finishing quickly is the assertion.
#[test]
fn a_cancel_reaches_a_backend_that_will_not_let_go() {
    let _env = guard();
    let server = server();

    fault("STUB_HANG", Some("1"));
    let job = post(&server);
    let location = job.as_str();
    let reading = {
        let server_ref: &Server = &server;
        std::thread::scope(|scope| {
            let stuck = scope.spawn(move || next(server_ref, location).drain().is_err());
            // Wait until the read is really in flight. The status flips to
            // Processing before the ticket is written to the device, and a cancel
            // that arrives before `sane_read` is answered by `sane_start` instead.
            for _ in 0..200 {
                if state(server_ref).contains("<pwg:State>Processing</pwg:State>") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_millis(500));
            let cancelled_at = Instant::now();
            assert_eq!(
                server_ref
                    .handle(&Request::new(Method::Delete, location, Vec::new()))
                    .status,
                200,
                "the daemon stopped answering while one scan was stuck"
            );
            assert!(stuck.join().expect("the reading thread panicked"));
            cancelled_at.elapsed()
        })
    };
    fault("STUB_HANG", None);

    assert!(
        reading < Duration::from_secs(4),
        "the stuck read let go after {reading:?}, which is the stub's own deadline \
         rather than the cancel"
    );
    assert_eq!(
        next(&server, location).status,
        404,
        "a cancelled job has no page"
    );
    assert!(state(&server).contains("<pwg:State>Idle</pwg:State>"));
}

/// A ticket that was taken and never came back for.
///
/// The phone that goes to sleep holding a job is the reason a scanner looks dead
/// to the rest of the house: every later client is told 423 and only a restart
/// frees the device. Giving it up on a clock, rather than on a page, is the way
/// out — and the answer the next client gets has to be a scan.
#[test]
fn a_ticket_nobody_came_back_for_gives_the_scanner_back() {
    let _env = guard();
    let server = server_with(Duration::from_millis(700));

    post(&server);
    assert_eq!(
        server
            .handle(&Request::new(
                Method::Post,
                "/eSCL/ScanJobs",
                ticket().into_bytes(),
            ))
            .status,
        423,
        "a second client while one job holds the device"
    );

    std::thread::sleep(Duration::from_millis(900));
    // Nothing purges on its own: the expired job is let go by the next request,
    // which is the difference from upstream's `PurgeThread` and costs nothing here.
    let idle = state(&server);
    assert!(idle.contains("<pwg:State>Idle</pwg:State>"), "{idle}");

    let location = post(&server);
    let mut page = next(&server, &location);
    let bytes = page
        .drain()
        .expect("an abandoned job did not take the scanner with it");
    assert!(
        bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]),
        "the scan after the abandoned one was not a JPEG: {} bytes",
        bytes.len()
    );
}

/// A page that was promised and never written.
///
/// Three ordinary things look identical to a job: a `HEAD`, which is answered from the
/// headers alone, a socket that dies before the first byte of the body, and a response
/// discarded on the way to a client. The flag that says "one page at a time" went up
/// before any of them and came down only inside the body, so it outlived the page — and
/// a job holding that flag looked like a job in use, which the abandonment sweep used
/// to leave alone. The result was the report this daemon exists to answer: a scanner
/// that tells every later press "busy" until the daemon is restarted. It came true on
/// the box with nothing more unusual than a browser pressing the page's buttons twice.
#[test]
fn a_page_that_was_never_written_does_not_eat_the_scanner() {
    let _env = guard();
    let server = server_with(Duration::from_secs(2));
    let location = post(&server);
    let first = next(&server, &location);
    assert_eq!(first.status, 200, "the page the ticket bought: {}", state(&server));
    drop(first);

    // The flag is off again, so the page the ticket bought is still there.
    let mut page = next(&server, &location);
    assert_eq!(
        page.status,
        200,
        "a response nobody wrote ate the page: {}",
        state(&server)
    );
    let bytes = page.drain().expect("the page is encodable");
    assert!(
        bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]),
        "the page after the unwritten one was not a JPEG: {} bytes",
        bytes.len()
    );

    // Now the same abandonment with nobody to come back for it. The device has to be
    // free on the clock, which is only true if an in-flight flag does not exempt a job
    // from it.
    let location = post(&server);
    drop(next(&server, &location));
    std::thread::sleep(Duration::from_millis(2_200));
    let idle = state(&server);
    assert!(idle.contains("<pwg:State>Idle</pwg:State>"), "{idle}");

    let location = post(&server);
    let mut page = next(&server, &location);
    assert_eq!(page.status, 200, "the abandoned page held the device");
    assert!(!page.drain().unwrap().is_empty());
}

/// The page's buttons post a form to the scanner's own path, which is not the door a
/// program uses. `download`, `preview` and `cancel` all arrive here.
fn press(server: &Server, fields: &str) -> String {
    let mut page = server.handle(&Request::new(
        Method::Post,
        "/eSCL",
        fields.as_bytes().to_vec(),
    ));
    assert_eq!(page.status, 200, "the page refused its own button");
    String::from_utf8_lossy(&page.drain().expect("the page has a body")).into_owned()
}

/// Wait for the read to be genuinely parked, for the reason given in
/// `a_cancel_reaches_a_backend_that_will_not_let_go`: the status flips to Processing
/// before the ticket reaches the device, and a Stop that lands inside that window is
/// answered by `sane_start` rather than by the hung `sane_read` — the page in flight
/// still comes out, which is its own story and not the one this test tells.
fn parked(server: &Server) {
    for _ in 0..200 {
        if state(server).contains("<pwg:State>Processing</pwg:State>") {
            std::thread::sleep(Duration::from_millis(500));
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the scan never said it was running");
}

/// The Stop button against a device that will not let go.
///
/// A phone sends `DELETE`; a browser can only post, and what it posts is a form field.
/// Both reach `Jobs::stop`, and what this checks is the promise written on the button:
/// the page comes back saying the scanner is free, the stuck read lets go on the spot,
/// the button disappears with the job it referred to, and the next press is a scan
/// rather than a 423.
#[test]
fn stopping_from_the_page_frees_a_device_that_will_not_let_go() {
    let _env = guard();
    let server = server();
    let server_ref: &Server = &server;

    fault("STUB_HANG", Some("1"));
    let location = post(&server);
    let job_uri = location.as_str();
    let let_go = std::thread::scope(|scope| {
        let reading = scope.spawn(move || next(server_ref, job_uri).drain().is_err());
        parked(server_ref);
        let stopped_at = Instant::now();
        let html = press(server_ref, "cancel=Stop+and+free+the+scanner");
        assert!(html.contains("free again"), "{html}");
        assert!(
            !html.contains("name=\"cancel\""),
            "the page still offers Stop once nothing is scanning: {html}"
        );
        assert!(reading.join().expect("the reading thread panicked"));
        stopped_at.elapsed()
    });
    fault("STUB_HANG", None);

    assert!(
        let_go < Duration::from_secs(4),
        "Stop took {let_go:?}, which is the stub's own deadline rather than the cancel"
    );
    assert_eq!(
        next(&server, &location).status,
        404,
        "a stopped job still hands out a page"
    );
    let idle = state(&server);
    assert!(idle.contains("<pwg:State>Idle</pwg:State>"), "{idle}");

    let location = post(&server);
    let mut page = next(&server, &location);
    assert_eq!(page.status, 200, "a scan that was stopped held the device");
    assert!(!page.drain().expect("the next scan is a scan").is_empty());
}

/// A cancel is only ever asked of a backend that has not come back on its own, so the
/// child that received one is not idle however the reply bookkeeping reads — and the
/// goodbye that follows must be the long one. `STUB_DEAF` is that backend: `sane_read`
/// ignores `sane_cancel` and `sane_close` takes twenty seconds, which is exactly where a
/// `SIGKILL` would land, on the thread the backend is still holding.
#[test]
fn a_child_we_cancelled_waits_out_the_long_goodbye() {
    let _env = guard();
    fault("STUB_HANG", Some("1"));
    fault("STUB_DEAF", Some("1"));
    let proxy = Proxy::with_program(Path::new(AIRSAND), FLAT).expect("the stub child starts");
    proxy.start_scan().expect("the stub opens and starts");
    let pid = proxy.pid().expect("a child to watch");

    // Nothing is in flight: `start_scan` was asked and answered. This is the page that
    // failed and released, reaching `release()` with a cancel behind it.
    proxy.request_cancel();
    proxy.leave(Duration::from_millis(300));
    std::thread::sleep(Duration::from_secs(2));

    let held = format!("/proc/{pid}");
    assert!(
        Path::new(&held).exists(),
        "the child was stopped {}ms after a cancel it was told about",
        300
    );

    // Left to itself the stub lets go, so this is not a process that outlives its
    // meaning; the kill only ends the test early rather than the scanner.
    fault("STUB_DEAF", None);
    fault("STUB_HANG", None);
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
}

/// The same budget without the cancel, so the rule above cannot quietly become "never
/// stop a child": a child asked to close, with nothing inside it, is gone at once.
#[test]
fn a_child_with_nothing_inside_it_still_leaves() {
    let _env = guard();
    fault("STUB_HANG", Some("1"));
    fault("STUB_DEAF", None);
    let proxy = Proxy::with_program(Path::new(AIRSAND), FLAT).expect("the stub child starts");
    proxy.start_scan().expect("the stub opens and starts");
    let pid = proxy.pid().expect("a child to watch");

    proxy.leave(Duration::from_millis(300));
    let held = format!("/proc/{pid}");
    let gone = Instant::now();
    while gone.elapsed() < Duration::from_secs(6) && Path::new(&held).exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    fault("STUB_HANG", None);

    assert!(
        !Path::new(&held).exists(),
        "an idle child was still running after {:?}",
        gone.elapsed()
    );
}
