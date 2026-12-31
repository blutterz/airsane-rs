//! The operating system's own account of what is plugged in, asked without the backend.
//!
//! Linux learns of device changes from a netlink thread or a sysfs poll; macOS
//! uses IOKit USB notifications and falls back to periodic SANE-list checks.
//! The C++ daemon learns of a device or network event from a netlink thread and
//! answers it by rebuilding itself in place — the teardown window it dies in (see
//! DEPLOY.md, *What the old daemon dies of*). This is the same input with a different
//! reaction: an event is only a reason to ask the backend, in a *child*, what it has
//! now. Nothing here opens a device, loads a library, or touches a listener; the whole
//! point of the file is that the process answering the LAN can be told the scanner is
//! gone without being the one to find out.
//!
//! Two sources, because the daemon runs as `saned` and a netlink multicast bind is the
//! kind of thing a box may refuse:
//!
//! * `NETLINK_KOBJECT_UEVENT`, which is what `udev` listens to. Edge-triggered, free.
//! * `/sys/bus/usb/devices`, polled. Needs no privilege, and a directory read of a
//!   dozen names is cheaper than the probe it exists to trigger.
//!
//! Neither is narrowed to *our* scanner, deliberately: the name a SANE backend reports
//! carries the USB bus and device numbers, and those are exactly what move when a
//! printer is replugged, so a filter built on them would catch the removal and miss the
//! return. The caller re-enumerates and differs instead, which makes a spurious event
//! cost one probe child and nothing else.

// Only the socket half is unix, and on other platforms the fields it reads and the
// helpers that name a device are the parser's tests' alone.
#![cfg_attr(not(unix), allow(dead_code))]

#[cfg(any(target_os = "linux", test))]
use std::collections::BTreeSet;
#[cfg(any(target_os = "linux", test))]
use std::hash::Hasher;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
#[path = "uevent_macos.rs"]
mod macos;

/// What the kernel says happened to something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub action: Action,
    /// `SUBSYSTEM=`, e.g. `usb`, `usbmisc`, `net`.
    pub subsystem: String,
    /// `PRODUCT=vid/pid/bsd` as its first two numbers, when the event carries them.
    pub product: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Appear,
    Leave,
    /// Anything else — `change`, `bind`, `move`.
    Other,
}

impl Event {
    /// A device appearing or disappearing on the USB bus: the only two things that can
    /// move a scanner's name.
    pub fn is_usb_change(&self) -> bool {
        self.subsystem == "usb" && !matches!(self.action, Action::Other)
    }
}

/// One uevent datagram: `action@/devices/…` then NUL-separated `KEY=value`.
///
/// A datagram that is not a uevent, or that names no subsystem, is `None` rather than a
/// guess: no answer keeps the daemon serving, a wrong one spends a probe for nothing.
pub fn parse(datagram: &[u8]) -> Option<Event> {
    // The kernel does not promise to terminate the last field, and the header is not a
    // `KEY=value` at all, so the walk starts one field in.
    let text = std::str::from_utf8(datagram).ok()?;
    let mut fields = text.split('\0').filter(|field| !field.is_empty());
    let head = fields.next()?.split('@').next()?;
    let action = match head {
        "add" => Action::Appear,
        "remove" => Action::Leave,
        _ => Action::Other,
    };
    let mut subsystem = String::new();
    let mut product = None;
    for field in fields {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "SUBSYSTEM" => subsystem = value.to_string(),
            "PRODUCT" => product = usb_product(value),
            _ => {}
        }
    }
    if subsystem.is_empty() {
        return None;
    }
    Some(Event {
        action,
        subsystem,
        product,
    })
}

/// `PRODUCT=4b8/1188/1126` — vendor and product in hex, the configuration left out.
fn usb_product(value: &str) -> Option<(u32, u32)> {
    let mut parts = value.split('/');
    let vendor = u32::from_str_radix(parts.next()?, 16).ok()?;
    let product = u32::from_str_radix(parts.next()?, 16).ok()?;
    Some((vendor, product))
}

/// Which of the two sources this box allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The kernel's uevent multicast group.
    Kernel,
    /// A poll of sysfs, because the socket was refused.
    Sysfs,
    /// IOKit notifications for USB service appearance and termination.
    Native,
    /// Periodic scanner-list checks when IOKit is unavailable.
    Polling,
}

#[cfg(target_os = "linux")]
use crate::netlink;

/// The one thing this file asks of a netlink socket: the kernel's own uevent group.
///
/// The reason the call gave is kept in the sentence this becomes, because the note is the
/// only trace of a box that refused the bind, and an operator has to be able to tell a
/// kernel with no such socket from one that will not share its events.
#[cfg(target_os = "linux")]
fn open_uevent() -> Result<i32, String> {
    netlink::open(
        netlink::NETLINK_KOBJECT_UEVENT,
        netlink::KERNEL_UEVENT_GROUP,
    )
    .map_err(|e| format!("cannot join the kernel's uevent group: {e}"))
}

/// Whether the USB tree has possibly changed, from whichever source the box gives.
pub struct Watcher {
    kind: Kind,
    /// The Linux kernel feed.
    #[cfg(target_os = "linux")]
    fd: Option<i32>,
    #[cfg(target_os = "linux")]
    buffer: Vec<u8>,
    /// Consecutive ticks on which `poll` reported the socket broken, as opposed to merely
    /// quiet — which is what it reports all day for a scanner that stays plugged in.
    #[cfg(target_os = "linux")]
    failures: usize,
    /// The sysfs signature seen at the last [`peek`](Self::peek).
    #[cfg(target_os = "linux")]
    seen: u64,
    #[cfg(target_os = "macos")]
    native: Option<macos::NativeWatcher>,
    #[cfg(target_os = "macos")]
    next_poll: Instant,
}

/// A uevent datagram is a path plus a few dozen `KEY=value` lines; 8 KB covers the
/// largest one the kernel writes for a USB device.
#[cfg(target_os = "linux")]
const DATAGRAM: usize = 8 * 1024;
/// Enough erroring ticks in a row to be a dead socket rather than a quiet one. At the
/// watcher's quarter-second tick this is sixteen seconds of a kernel that will not talk.
#[cfg(target_os = "linux")]
const GIVE_UP: usize = 64;
#[cfg(target_os = "macos")]
const POLL_INTERVAL: Duration = Duration::from_secs(30);
#[cfg(target_os = "macos")]
const NATIVE_RECHECK: Duration = Duration::from_secs(300);

impl Watcher {
    /// Prefer native notifications; keep polling fallbacks available so the daemon
    /// still notices devices when an event source cannot be started.
    pub fn open() -> (Watcher, Kind, Option<String>) {
        #[cfg(target_os = "macos")]
        {
            match macos::NativeWatcher::open() {
                Ok(native) => {
                    let watcher = Watcher {
                        kind: Kind::Native,
                        native: Some(native),
                        next_poll: Instant::now() + NATIVE_RECHECK,
                    };
                    return (watcher, Kind::Native, None);
                }
                Err(reason) => {
                    let watcher = Watcher {
                        kind: Kind::Polling,
                        native: None,
                        next_poll: Instant::now() + POLL_INTERVAL,
                    };
                    return (
                        watcher,
                        Kind::Polling,
                        Some(format!(
                            "{reason}; checking the SANE device list every {} seconds",
                            POLL_INTERVAL.as_secs()
                        )),
                    );
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            let refused = match open_uevent() {
                Ok(fd) => {
                    return (
                        Watcher {
                            kind: Kind::Kernel,
                            fd: Some(fd),
                            buffer: vec![0u8; DATAGRAM],
                            failures: 0,
                            seen: 0,
                        },
                        Kind::Kernel,
                        None,
                    );
                }
                Err(reason) => reason,
            };
            let mut watcher = Watcher {
                kind: Kind::Sysfs,
                fd: None,
                buffer: Vec::new(),
                failures: 0,
                seen: 0,
            };
            watcher.seen = signature();
            (
                watcher,
                Kind::Sysfs,
                Some(format!("{refused}; watching /sys/bus/usb/devices instead")),
            )
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// True once the tree has changed since this was last asked. Never blocks, never
    /// sleeps: what a change is worth is the caller's decision, not this one's.
    pub fn peek(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        {
            if let Some(fd) = self.fd {
                match netlink::ready(fd) {
                    // The answer a scanner that stays plugged in gives all day, and no
                    // verdict on the socket: a queue that is empty is not a socket that is
                    // refusing.
                    0 => return false,
                    // An error is a verdict, and the only thing that counts against the feed.
                    n if n < 0 => return self.give_up(),
                    _ => self.failures = 0,
                }
                let mut changed = false;
                // Drained to empty, so a burst of a dozen events inside one tick is one
                // reload — which is the thing the C++ daemon gets wrong with a thread that
                // sleeps between them.
                while let Some(n) = netlink::take(fd, &mut self.buffer) {
                    if let Some(event) = parse(&self.buffer[..n]) {
                        changed |= event.is_usb_change();
                    }
                }
                return changed;
            }
            self.peek_sysfs()
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(native) = &self.native {
                if native.take_changed() {
                    self.next_poll = Instant::now() + NATIVE_RECHECK;
                    return true;
                }
            }
            if Instant::now() >= self.next_poll {
                self.next_poll = Instant::now()
                    + if self.native.is_some() {
                        NATIVE_RECHECK
                    } else {
                        POLL_INTERVAL
                    };
                return true;
            }
            false
        }
    }

    /// Count a tick on which the kernel's socket could not be talked to, keep the sysfs
    /// account up to date meanwhile, and hand the watching over for good once the errors
    /// have gone on long enough to be the socket rather than a sleeping kernel.
    #[cfg(target_os = "linux")]
    fn give_up(&mut self) -> bool {
        self.failures += 1;
        if self.failures >= GIVE_UP {
            if let Some(fd) = self.fd.take() {
                netlink::shut(fd);
            }
            self.kind = Kind::Sysfs;
        }
        self.peek_sysfs()
    }

    #[cfg(target_os = "linux")]
    fn peek_sysfs(&mut self) -> bool {
        let now = signature();
        let changed = now != self.seen;
        self.seen = now;
        changed
    }
}

#[cfg(target_os = "linux")]
impl Drop for Watcher {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            netlink::shut(fd);
        }
    }
}

/// The USB devices the kernel has, as one number. A replug moves at least one name into
/// the set or out of it, which is all a watcher has to notice; what the device *is* is
/// the backend's business, not this file's.
#[cfg(target_os = "linux")]
fn signature() -> u64 {
    let Ok(entries) = std::fs::read_dir("/sys/bus/usb/devices") else {
        // A tree that cannot be read is a tree that has not changed. Saying otherwise
        // would make every tick look like a replug, and the probe that follows it.
        return 0;
    };
    digest(
        entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| is_usb_device(name)),
    )
}

/// A device rather than an interface or a port: `3-1` is the printer, `3-1:1.0` is one
/// of its interfaces, and reacting to the interface as well would double every reload
/// without adding one fact.
#[cfg(any(target_os = "linux", test))]
fn is_usb_device(name: &str) -> bool {
    let Some((bus, rest)) = name.split_once('-') else {
        return false;
    };
    !bus.is_empty()
        && bus.bytes().all(|b| b.is_ascii_digit())
        && rest
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_digit())
        && !rest.contains(':')
}

/// Order-independent digest of a set of names.
#[cfg(any(target_os = "linux", test))]
fn digest(names: impl Iterator<Item = String>) -> u64 {
    let sorted: BTreeSet<String> = names.collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for name in sorted {
        hasher.write(name.as_bytes());
        hasher.write_u8(0);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_watcher_starts_with_iokit_or_a_polling_fallback() {
        let (watcher, kind, note) = Watcher::open();
        assert!(matches!(kind, Kind::Native | Kind::Polling));
        assert_eq!(watcher.kind(), kind);
        if kind == Kind::Polling {
            assert!(
                note.unwrap().contains("checking the SANE device list"),
                "the fallback must say what it polls"
            );
        }
    }

    fn datagram(head: &str, fields: &[&str]) -> Vec<u8> {
        let mut bytes = head.as_bytes().to_vec();
        bytes.push(0);
        for field in fields {
            bytes.extend_from_slice(field.as_bytes());
            bytes.push(0);
        }
        bytes
    }

    /// The shape a real `remove` for this printer has, reduced to the fields that
    /// matter.
    #[test]
    fn a_removal_reads_as_a_removal() {
        let d = datagram(
            "remove@/devices/platform/101c0000.usb/usb3/3-1",
            &[
                "ACTION=remove",
                "DEVPATH=/devices/platform/101c0000.usb/usb3/3-1",
                "SUBSYSTEM=usb",
                "PRODUCT=4b8/1188/1126",
                "TYPE=usb_device",
                "BUSNUM=003",
                "DEVNUM=002",
            ],
        );
        let event = parse(&d).expect("a uevent");
        assert_eq!(event.action, Action::Leave);
        assert_eq!(event.subsystem, "usb");
        assert_eq!(event.product, Some((0x4b8, 0x1188)));
        assert!(event.is_usb_change());
    }

    /// A network interface coming or going is the event the C++ daemon rebuilds itself
    /// over. Here it is not a reason to touch anything: the listener is on the wildcard
    /// and no scanner's name has moved.
    #[test]
    fn an_address_event_is_not_a_device_event() {
        let d = datagram(
            "add@/devices/virtual/net/wlan0",
            &["ACTION=add", "SUBSYSTEM=net", "INTERFACE=wlan0"],
        );
        let event = parse(&d).expect("a net uevent");
        assert_eq!(event.subsystem, "net");
        assert!(!event.is_usb_change());
    }

    /// The printer's interfaces announce themselves beside the device, and a
    /// `usbmisc` claim is a file node rather than a device on the bus.
    #[test]
    fn an_interface_is_the_devices_news_not_its_own() {
        let misc = datagram(
            "add@/devices/platform/…/usb3/3-1:1.0",
            &["SUBSYSTEM=usbmisc", "PRODUCT=4b8/1188/1126"],
        );
        assert!(!parse(&misc).unwrap().is_usb_change());
        assert!(parse(&datagram("add@/x", &["SUBSYSTEM=usb"]))
            .unwrap()
            .is_usb_change());
    }

    /// `bind`/`unbind`/`change` move a driver, not a cable. Reacting to them would make
    /// every suspend of the box a reload.
    #[test]
    fn a_driver_being_bound_is_neither() {
        for action in ["change", "bind", "unbind", "move"] {
            let d = datagram(&format!("{action}@/x"), &["SUBSYSTEM=usb"]);
            let event = parse(&d).unwrap();
            assert_eq!(event.action, Action::Other, "{action}");
            assert!(!event.is_usb_change(), "{action}");
        }
    }

    /// The last field may arrive without its terminator, and a parser that assumes one
    /// drops the field it most needed.
    #[test]
    fn a_field_that_ends_the_datagram_is_still_read() {
        let mut d = b"remove@/x".to_vec();
        d.push(0);
        d.extend_from_slice(b"SUBSYSTEM=usb");
        assert!(parse(&d).unwrap().is_usb_change());
    }

    #[test]
    fn a_datagram_that_names_nothing_is_no_news() {
        assert!(parse(&[]).is_none());
        assert!(parse(b"garbage with no fields").is_none());
        assert!(parse(&datagram("add@/x", &["ACTION=add"])).is_none());
        // No PRODUCT is normal, for a hub or a device the kernel has not described.
        assert_eq!(parse(&datagram("add@/x", &["SUBSYSTEM=usb"]))
            .unwrap()
            .product, None);
        assert_eq!(
            parse(&datagram("add@/x", &["SUBSYSTEM=usb", "PRODUCT=not/hex"]))
                .unwrap()
                .product,
            None
        );
    }

    #[test]
    fn only_a_device_moves_the_tree() {
        assert!(is_usb_device("3-1"));
        assert!(is_usb_device("3-1.4"));
        assert!(!is_usb_device("3-1:1.0"), "an interface is not a device");
        assert!(!is_usb_device("usb3"), "a host controller is not a device");
        assert!(!is_usb_device("mmc0"));
        assert!(!is_usb_device("3"));
    }

    /// The fallback has to tell a replug from a redraw of the same list, and the order
    /// the kernel hands the names in is not one of the facts.
    #[test]
    fn a_set_of_names_is_one_number_whatever_its_order() {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let one = digest(names(&["3-1", "2-1"]).into_iter());
        let same = digest(names(&["2-1", "3-1"]).into_iter());
        let moved = digest(names(&["2-1", "3-2"]).into_iter());
        let fewer = digest(names(&["2-1"]).into_iter());
        assert_eq!(one, same);
        assert_ne!(one, moved);
        assert_ne!(one, fewer);
        assert_ne!(one, digest(names(&[]).into_iter()));
    }
}
