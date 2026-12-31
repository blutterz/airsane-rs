//! The box's own addresses, and the one thing done when one of them moves.
//!
//! `access.conf`'s `local on *` is expanded from the route tables at the moment the file is
//! read, so the shipped rule means *"the networks this box is on"* with the answer frozen
//! since startup. When a router reboots and hands out a new prefix, the listener is fine — it
//! was bound to the wildcard, and every address that appears later is already served — and
//! the gate is not: measured on the box, a client at a new `fd00:26::1` was accepted by the
//! socket and then refused in the journal, `refused by access.conf: no rule covers this
//! address`. That is the reported symptom of a scanner that has died, reached by a route
//! advertisement rather than by a cable.
//!
//! So an address is a reason to read the files again, on the same socket, which is the path
//! `SIGHUP` already walks and which costs a scan nothing: the reload re-describes the
//! scanners from the models already in hand, and a device that stays named keeps its jobs.
//!
//! The kernel's announcement is the reason to *look*, not the answer: it also fires when an
//! address's lifetimes refresh while the address stays where it was, so the look is the digest
//! of the interface networks, and only a moved digest is a reload. Linux uses
//! `NETLINK_ROUTE` address groups with a route-table polling fallback; macOS polls the
//! `getifaddrs` result directly.
//!
//! Nothing here opens a device, loads a library, or touches a listener.

// The socket half is Linux-only, and the import above and the numbers beside it are the half
// that reads it.
#![cfg_attr(not(target_os = "linux"), allow(unused_imports, dead_code))]

use airsane_escl::{ReloadReason, Server};
use airsane_log::logln;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the listener wakes. On Linux this is a debounce clock rather than a poll; on macOS
/// it is the interval between `getifaddrs` snapshots.
const TICK: Duration = Duration::from_millis(250);
/// The floor under the quiet window, so that a router reboot — which is a dozen address
/// messages over a few seconds — is one reload rather than twelve. The device watcher's
/// number, for the same reason it has one.
const FLOOR: Duration = Duration::from_secs(5);
/// Enough erroring ticks in a row to be a dead socket rather than a quiet one: sixteen
/// seconds of a kernel that will not talk, at the same count the device watcher uses.
const GIVE_UP: usize = 64;
/// A route message is a header and an `ifaddrmsg`; 8 KB is more than the kernel writes, and
/// the reader does not need to know what is inside it.
const DATAGRAM: usize = 8 * 1024;

/// Start the thread, detached, as with the signal watcher: it holds the server, sleeps a
/// quarter-second between looks, and cleans up nothing, so there is nothing to wait for.
#[cfg(target_os = "linux")]
pub fn watch(server: Arc<Server>, quiet: Duration) {
    std::thread::spawn(move || listen(server, quiet));
}

/// Platforms without the Linux route watcher keep the rules read at start.
#[cfg(target_os = "macos")]
pub fn watch(_server: Arc<Server>, _quiet: Duration) {
    std::thread::spawn(move || listen_poll(_server, _quiet));
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn watch(_server: Arc<Server>, _quiet: Duration) {}

#[cfg(target_os = "linux")]
fn listen(server: Arc<Server>, quiet: Duration) {
    let mut feed = Feed::open();
    logln!(
        "watching for addresses ({})",
        if feed.kernel {
            "kernel address events"
        } else {
            "route tables, polled"
        }
    );
    let declined = AtomicBool::new(false);
    let mut due: Option<Instant> = None;
    let mut last = Instant::now() - FLOOR;
    loop {
        if server.stopping() {
            return;
        }
        std::thread::sleep(TICK);
        if feed.peek() {
            due = Some(Instant::now() + quiet);
            continue;
        }
        // Two clocks, both the device watcher's: the quiet one waits a burst out, the floor
        // keeps a long one down. A `due` the floor has not reached is left standing rather
        // than dropped, so a storm delays a reload instead of losing one.
        let Some(at) = due else { continue };
        if Instant::now() < at || last.elapsed() < FLOOR {
            continue;
        }
        due = None;
        last = Instant::now();
        reload(&server, &declined);
    }
}

#[cfg(target_os = "macos")]
fn listen_poll(server: Arc<Server>, quiet: Duration) {
    logln!("watching for addresses (getifaddrs, polled)");
    let mut seen = airsane_config::access::signature();
    let declined = AtomicBool::new(false);
    let mut due: Option<Instant> = None;
    let mut last = Instant::now() - FLOOR;
    loop {
        if server.stopping() {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
        let now = airsane_config::access::signature();
        if compare(&mut seen, now) {
            due = Some(Instant::now() + quiet);
            continue;
        }
        let Some(at) = due else { continue };
        if Instant::now() < at || last.elapsed() < FLOOR {
            continue;
        }
        due = None;
        last = Instant::now();
        reload(&server, &declined);
    }
}

/// Ask for the files to be read again, unless the rules in force do not care where the box
/// is standing.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn reload(server: &Server, declined: &AtomicBool) {
    if !server.gate_follows_addresses() {
        // `allow 192.168.1.0/24` says the same thing whatever the kernel has since, and a
        // reload after every router advertisement would be work done to a file that cannot
        // mean it. Once, because a watcher that says nothing forever reads as one that died.
        if !declined.swap(true, Ordering::SeqCst) {
            logln!(
                "an address of this box changed; access.conf says nothing about \
                 this box's own networks, so nothing was re-read"
            );
        }
        return;
    }
    // The line stops short of the reason the files can now answer differently, because that
    // reason is the same in the daemon's own words whoever asked: `Stop::Reload` names it.
    logln!("an address of this box changed; re-reading the files on the same socket");
    server.request_reload_for(ReloadReason::Address);
}

/// Which of the two sources this box gave, and what it last saw. Shaped as the device
/// watcher is — the fields exist on every platform so the struct is one shape, and only the
/// socket half is unix code.
#[cfg(target_os = "linux")]
struct Feed {
    /// Whether the kernel's feed is open, which is what the start-up line says.
    kernel: bool,
    fd: Option<i32>,
    buffer: Vec<u8>,
    /// Consecutive ticks on which `poll` said the socket was broken rather than merely quiet.
    /// A quiet socket is the normal answer all day and must not count against it.
    failures: usize,
    seen: u64,
}

#[cfg(target_os = "linux")]
impl Feed {
    fn open() -> Feed {
        let mut feed = Feed {
            kernel: false,
            fd: None,
            buffer: Vec::new(),
            failures: 0,
            seen: airsane_config::access::signature(),
        };
        match airsane_sane::netlink::open(
            airsane_sane::netlink::NETLINK_ROUTE,
            airsane_sane::netlink::IFADDR_GROUPS,
        ) {
            Ok(fd) => {
                feed.kernel = true;
                feed.fd = Some(fd);
                feed.buffer = vec![0u8; DATAGRAM];
            }
            Err(e) => logln!(
                "warning: cannot join the kernel's address groups: {e}; polling \
                 /proc/net instead"
            ),
        }
        feed
    }

    /// True when an address moved since this was last asked. Never blocks.
    fn peek(&mut self) -> bool {
        let Some(fd) = self.fd else {
            return self.poll();
        };
        match airsane_sane::netlink::ready(fd) {
            // Both the ordinary answers: nothing to read, and nothing said about the
            // socket's future either way.
            0 => false,
            n if n < 0 => {
                self.failures += 1;
                if self.failures >= GIVE_UP {
                    airsane_sane::netlink::shut(fd);
                    self.fd = None;
                    self.kernel = false;
                    self.seen = airsane_config::access::signature();
                    logln!(
                        "the address socket stopped answering; polling /proc/net \
                         instead"
                    );
                }
                self.poll()
            }
            _ => {
                self.failures = 0;
                // Drained to empty, so one burst is one look rather than one reload per
                // message. What the message says is still not decoded — that would add a place
                // to be wrong about byte order — but it is no longer taken at its word, because
                // the kernel sends `RTM_NEWADDR` to refresh an address's *lifetimes*, and on
                // this box that is the ordinary case rather than the rare one. Measured
                // 2026-12-28: forty reloads between 17:05 and 19:43, and a ten-minute window in
                // which the address set hashed to one value across 26 samples while five
                // reloads went out. `ip addr change 203.0.113.7/32 dev lo valid_lft 600
                // preferred_lft 600` reproduces it on demand: one notification, byte-identical
                // tables. So the message is the reason to look and the digest is the reason to
                // act, which is the same rule the polled fallback already runs on.
                while airsane_sane::netlink::take(fd, &mut self.buffer).is_some() {}
                self.poll()
            }
        }
    }

    /// Read the two route tables and say whether what they amount to moved since last time.
    fn poll(&mut self) -> bool {
        compare(&mut self.seen, airsane_config::access::signature())
    }
}

/// The one decision both feeds end at: the digest moved, or it did not. Split out of `Feed`
/// so the case that took the fix — a notification whose set turns out unchanged — is a test
/// rather than a window of journal lines on a box nobody is watching.
fn compare(seen: &mut u64, now: u64) -> bool {
    let changed = *seen != now;
    *seen = now;
    changed
}

#[cfg(target_os = "linux")]
impl Drop for Feed {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            airsane_sane::netlink::shut(fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::compare;

    /// The storm, in three calls. The kernel announces a lifetime refresh for an address that
    /// did not move; a watcher that treats the announcement as the answer re-reads the files
    /// and re-describes every scanner for nothing, which is what forty lines of
    /// `an address of this box changed` between 17:05 and 19:43 on 2026-12-28 were.
    #[test]
    fn a_notification_whose_digest_is_unchanged_is_not_a_reason_to_reload() {
        let mut seen = 7;
        assert!(
            !compare(&mut seen, 7),
            "the same set, however many times it was announced"
        );
        assert!(compare(&mut seen, 8), "a moved set is the one thing that asks");
        assert_eq!(seen, 8, "and it is remembered, so it is not a change twice");
        assert!(!compare(&mut seen, 8));
    }
}
