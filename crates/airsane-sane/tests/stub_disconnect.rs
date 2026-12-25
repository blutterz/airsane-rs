//! The regression that motivated this rewrite: a scanner that vanishes
//! mid-scan must produce an error and a clean close, never a crash. In the C++
//! original the purge thread dropped the last job reference and ran
//! `sane_close` on a half-destroyed `epsonds` session.
//!
//! One environment knob per file: the stub reads it once per process.
#![cfg(feature = "stub")]

use airsane_sane::sys::SANE_STATUS_IO_ERROR;
use airsane_sane::SaneWorker;

#[test]
fn going_offline_mid_scan_is_reported_and_closed_on_its_own_thread() {
    std::env::set_var("STUB_DISCONNECT_AFTER", "1");

    let worker = SaneWorker::start("stub:flat").expect("stub:flat opens");
    worker.start_scan().unwrap();
    worker.read(4096).unwrap();

    let err = worker.read(4096).expect_err("second read must fail");
    assert_eq!(err.status(), Some(SANE_STATUS_IO_ERROR));
    assert!(err.is_gone(), "{err} must mean the device is gone");

    // Gone means gone: the backend stops listing it, so the daemon withdraws
    // the scanner instead of retrying it in a loop.
    let names: Vec<String> = airsane_sane::enumerate(true)
        .unwrap()
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert!(
        !names.iter().any(|n| n == "stub:flat"),
        "device still listed after disconnect: {names:?}"
    );
    assert!(SaneWorker::start("stub:flat").is_err());

    // Closing the dead session is the path that used to segfault.
    worker.shutdown();
    assert!(!worker.is_alive());
    drop(worker);
}
