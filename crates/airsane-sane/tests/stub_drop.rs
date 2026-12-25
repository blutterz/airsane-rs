//! Callers never hold the handle, so they can come and go in any order: the
//! purge path (drop without shutdown) and concurrent readers both have to be
//! safe. No environment knob in this file; it shares the process with the
//! default stub configuration.
#![cfg(feature = "stub")]

use airsane_sane::SaneWorker;
use std::sync::Arc;
use std::time::Instant;

#[test]
fn dropping_a_worker_without_shutdown_does_not_block_the_caller() {
    let worker = SaneWorker::start("stub:adf").unwrap();
    worker.start_scan().unwrap();

    // Deliberately no shutdown(): dropping the last reference is what the
    // scanner list does when a job is purged. Joining here would let a device
    // wedged in the kernel freeze the purge thread, so Drop only signals.
    let started = Instant::now();
    drop(worker);
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "drop blocked for {:?} on the device thread",
        started.elapsed()
    );

    // And the detached worker still closes the handle itself.
    let reopened = SaneWorker::start("stub:adf").expect("device unavailable after drop");
    assert!(reopened.is_alive());
    reopened.shutdown();
}

#[test]
fn many_threads_can_share_one_worker() {
    let worker = Arc::new(SaneWorker::start("stub:flat").unwrap());
    let mut threads = Vec::new();
    for _ in 0..8 {
        let worker = worker.clone();
        threads.push(std::thread::spawn(move || {
            let mut ok = 0;
            for _ in 0..20 {
                if worker.get("resolution").is_ok() {
                    ok += 1;
                }
                let _ = worker.parameters();
            }
            ok
        }));
    }
    let total: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
    assert_eq!(
        total,
        8 * 20,
        "every call must be serialised onto the worker"
    );
    worker.shutdown();
}
