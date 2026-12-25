//! `sane_cancel` is the one SANE entry point the daemon calls from a thread
//! other than the one owning the handle; the stub models a backend that only
//! unblocks because of it.
#![cfg(feature = "stub")]

use airsane_sane::sys::SANE_STATUS_CANCELLED;
use airsane_sane::SaneWorker;
use std::sync::Arc;

#[test]
fn cancelling_from_another_thread_unblocks_a_stuck_read() {
    std::env::set_var("STUB_HANG", "1");

    let worker = Arc::new(SaneWorker::start("stub:flat").unwrap());
    worker.start_scan().unwrap();

    let reader = {
        let worker = worker.clone();
        std::thread::spawn(move || worker.read(4096))
    };
    // Let the worker thread get inside sane_read.
    std::thread::sleep(std::time::Duration::from_millis(100));
    worker.request_cancel();

    let err = reader
        .join()
        .expect("reader thread survived the cancel")
        .expect_err("a cancelled read is an error, not data");
    assert_eq!(err.status(), Some(SANE_STATUS_CANCELLED));
    assert!(!err.is_gone(), "a cancel is our doing, not a lost device");

    // The handle still belongs to its worker, which closes it.
    assert!(worker.is_alive());
    worker.shutdown();
    assert!(!worker.is_alive());
}
