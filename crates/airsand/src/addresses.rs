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
//! Nothing here opens a device, loads a library, or touches a listener. The two sources are
//! the device watcher's two, for its two reasons: the kernel's `NETLINK_ROUTE` address
//! groups if the box will bind them, and a digest of the same route tables the file is parsed
//! from if it will not.

// The socket half is the only unix code, and the import above and the numbers beside it are
// the half that reads it.
#![cfg_attr(not(unix), allow(unused_imports, dead_code))]

use airsane_escl::{ReloadReason, Server};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the listener wakes. This is a debounce clock rather than a poll: the tick only
/// decides how soon after the last message the files are read, and the polled fallback costs
/// two small `/proc` reads.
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
#[cfg(unix)]
pub fn watch(server: Arc<Server>, quiet: Duration) {
    std::thread::spawn(move || listen(server, quiet));
}

/// Windows has no route socket and no `/proc/net`, so the rules are the ones read at start.
/// Said only when somebody typed the option that would have needed this, as the device
/// watcher's absence is.
#[cfg(not(unix))]
pub fn watch(_server: Arc<Server>, _quiet: Duration) {}

#[cfg(unix)]
fn listen(server: Arc<Server>, quiet: Duration) {
    let mut feed = Feed::open();
    eprintln!(
        "airsand: watching for addresses ({})",
        if feed.kernel {
            "kernel route events"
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

/// Ask for the files to be read again, unless the rules in force do not care where the box
/// is standing.
#[cfg(unix)]
fn reload(server: &Server, declined: &AtomicBool) {
    if !server.gate_follows_addresses() {
        // `allow 192.168.1.0/24` says the same thing whatever the kernel has since, and a
        // reload after every router advertisement would be work done to a file that cannot
        // mean it. Once, because a watcher that says nothing forever reads as one that died.
        if !declined.swap(true, Ordering::SeqCst) {
            eprintln!(
                "airsand: an address of this box changed; access.conf says nothing about \
                 this box's own networks, so nothing was re-read"
            );
        }
        return;
    }
    // The line stops short of the reason the files can now answer differently, because that
    // reason is the same in the daemon's own words whoever asked: `Stop::Reload` names it.
    eprintln!("airsand: an address of this box changed; re-reading the files on the same socket");
    server.request_reload_for(ReloadReason::Address);
}

/// Which of the two sources this box gave, and what it last saw. Shaped as the device
/// watcher is — the fields exist on every platform so the struct is one shape, and only the
/// socket half is unix code.
#[cfg(unix)]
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

#[cfg(unix)]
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
            Err(e) => eprintln!(
                "airsand: warning: cannot join the kernel's address groups: {e}; polling \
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
                    eprintln!(
                        "airsand: the address socket stopped answering; polling /proc/net \
                         instead"
                    );
                }
                self.poll()
            }
            _ => {
                self.failures = 0;
                // Drained to empty, so one burst is one reload. What the message says is not
                // asked: the groups bound are the two that mean an address of this box
                // appeared or went away, and the only thing worth doing with that is to read
                // the file again. Decoding `nlmsghdr` and `ifaddrmsg` would add a place to be
                // wrong about byte order and change nothing about the answer.
                let mut moved = false;
                while airsane_sane::netlink::take(fd, &mut self.buffer).is_some() {
                    moved = true;
                }
                moved
            }
        }
    }

    fn poll(&mut self) -> bool {
        let now = airsane_config::access::signature();
        let changed = now != self.seen;
        self.seen = now;
        changed
    }
}

#[cfg(unix)]
impl Drop for Feed {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            airsane_sane::netlink::shut(fd);
        }
    }
}
