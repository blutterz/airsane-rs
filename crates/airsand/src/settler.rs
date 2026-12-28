//! The clock that lets go of a run nobody came back for.
//!
//! `Jobs::sweep()` and `Spool::sweep()` have always held the rules: a job idle past its
//! timeout is cancelled, a batch idle past `BATCH_TIMEOUT` is released, a half-written file or an
//! orphaned `.batch-…` directory past its own is deleted. What neither has ever had is a moment of
//! its own. `Jobs::sweep()` ran from `Jobs::take()` and `Jobs::state()`, `Spool::sweep()` from
//! start-up and from before each write — so every rule was applied *on the way to doing something
//! else*, which is the right shape for a retention policy and the wrong shape for an abandonment:
//! a person who presses 取消, closes the tab, or walks away mid-collate leaves the daemon with
//! nothing further on its way, and the pages sat wherever they were until some later client asked
//! `ScannerStatus` or a later scan wrote a file. Measured on the box, a batch directory made at
//! 16:14 was still there at 17:15 because nothing between those times asked.
//!
//! So this thread asks, on two clocks. The job and batch list is two mutexes and a
//! `SystemTime` per row — a minute is generous, and it is what makes `BATCH_TIMEOUT` a promise
//! rather than an aspiration: a batch nobody finished is released at 600 s whether or not anybody
//! is polling, which is why `spool::STALE_BATCH` can be the three times longer margin it is. The
//! spool sweep is a directory walk over the scans, and it only ever deletes what its own clocks
//! already condemned, so five minutes is the difference between a restart cleaning an orphan at
//! once and cleaning it at the next page — nothing more, and no reason to pay for the walk sooner.
//!
//! A separate thread rather than the address watcher's tick because the two have nothing to do
//! with each other: that loop exists to notice a cable-shaped event and answers to `--reload`,
//! and a sweep must run on a box with `--hotplug=false` and a `--reload` of an hour.

use airsane_escl::Server;
use airsane_log::logln;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the runs are asked whether they are finished with.
const RUNS: Duration = Duration::from_secs(60);
/// How often the disk is asked whether it holds anything nobody will finish.
const DISK: Duration = Duration::from_secs(300);
/// The wake is a timer, so it is coarse on purpose: four cores and a scanner on a cable do not
/// need a tenth of a second of accuracy about a rule measured in minutes.
const TICK: Duration = Duration::from_secs(5);

/// Start the thread, detached, as with the signal watcher: it holds the server, sleeps, and, on
/// each wake, applies the rules the sweep functions already apply. There is nothing to wait for
/// and nothing to clean up, so nothing is returned.
pub fn watch(server: Arc<Server>) {
    std::thread::spawn(move || settle(server));
}

fn settle(server: Arc<Server>) {
    let mut runs = Instant::now() + RUNS;
    let mut disk = Instant::now() + DISK;
    loop {
        if server.stopping() {
            return;
        }
        std::thread::sleep(TICK);
        let now = Instant::now();
        if now < runs {
            continue;
        }
        runs = now + RUNS;
        // Idle jobs and abandoned batches, on the lists' own clocks. `sweep` says nothing itself;
        // a release that actually deleted a batch directory is worth a line, because that is the
        // line a person counting the litter in `/var/lib/airsand/scans` looks for.
        if server.jobs().sweep() > 0 {
            logln!("a run nobody came back for was let go");
        }
        if now >= disk {
            disk = now + DISK;
            if let Some(spool) = server.spool() {
                spool.sweep();
            }
        }
    }
}
