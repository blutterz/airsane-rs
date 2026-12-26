//! The kernel's own account of what is plugged in, asked without the backend.
//!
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

use std::collections::BTreeSet;
use std::hash::Hasher;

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
}

#[cfg(unix)]
mod socket {
    //! The five libc calls a netlink socket needs, declared here rather than taken from
    //! a crate: this workspace links nothing beyond the libc the standard library
    //! already pulls in, so a cross build still needs no more than a linker.

    pub const AF_NETLINK: i32 = 16;
    pub const SOCK_RAW: i32 = 3;
    /// `SOCK_CLOEXEC`, so a backend child never inherits the kernel's feed across exec.
    pub const SOCK_CLOEXEC: i32 = 0o2000000;
    pub const NETLINK_KOBJECT_UEVENT: i32 = 15;
    pub const MSG_DONTWAIT: i32 = 0x40;
    /// `POLLIN`, from `poll.h`.
    const POLLIN: i16 = 0x0001;
    /// Group 1 is the kernel's own uevents. Group 2 is `udevd`'s, and a box where it is
    /// not running has nothing to say with it.
    pub const KERNEL_GROUP: u32 = 1;

    #[repr(C)]
    pub struct SockaddrNl {
        pub family: u16,
        pub pad: u16,
        pub pid: u32,
        pub groups: u32,
    }

    #[repr(C)]
    pub struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    impl PollFd {
        fn waiting(fd: i32) -> PollFd {
            PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            }
        }
    }

    extern "C" {
        fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
        fn bind(fd: i32, addr: *const SockaddrNl, len: u32) -> i32;
        fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
        fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
        fn close(fd: i32) -> i32;
    }

    pub fn open(groups: u32) -> Result<i32, String> {
        let fd = unsafe { socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_KOBJECT_UEVENT) };
        if fd < 0 {
            return Err("socket(NETLINK_KOBJECT_UEVENT) is not available".to_string());
        }
        let addr = SockaddrNl {
            family: AF_NETLINK as u16,
            pad: 0,
            pid: 0,
            groups,
        };
        let len = std::mem::size_of::<SockaddrNl>() as u32;
        if unsafe { bind(fd, &addr, len) } < 0 {
            unsafe { close(fd) };
            return Err("binding to the kernel's uevent group is refused".to_string());
        }
        Ok(fd)
    }

    /// Whether a `recv` here would return at once. `poll`'s own answer: `1` when the
    /// socket has a datagram, `0` when it has none — the normal reply from a box whose
    /// scanner is happily plugged in — and negative when the socket itself is broken.
    /// Only the last of those says anything about the socket's future.
    pub fn ready(fd: i32) -> i32 {
        let mut waiting = PollFd::waiting(fd);
        unsafe { poll(&mut waiting, 1, 0) }
    }

    /// One datagram, or `None` when the queue is empty. `EAGAIN`, an interrupted call and
    /// a broken socket are all `-1` here, and telling them apart needs thread-local
    /// errno for no benefit: whether the socket is worth asking again is [`ready`]'s
    /// answer, and this is only reached after it has said yes.
    pub fn take(fd: i32, buf: &mut [u8]) -> Option<usize> {
        let read = unsafe { recv(fd, buf.as_mut_ptr(), buf.len(), MSG_DONTWAIT) };
        (read > 0).then_some(read as usize)
    }

    pub fn shut(fd: i32) {
        unsafe { close(fd) };
    }
}

/// Whether the USB tree has possibly changed, from whichever source the box gives.
pub struct Watcher {
    kind: Kind,
    /// `Some` while the kernel's feed is open. Absent on a platform with no netlink,
    /// which leaves the sysfs half — the code that reads it is `#[cfg(unix)]`, the
    /// fields are not, so the struct is the same shape everywhere.
    fd: Option<i32>,
    buffer: Vec<u8>,
    /// Consecutive ticks on which `poll` reported the socket broken, as opposed to merely
    /// quiet — which is what it reports all day for a scanner that stays plugged in.
    failures: usize,
    /// The sysfs signature seen at the last [`peek`](Self::peek).
    seen: u64,
}

/// A uevent datagram is a path plus a few dozen `KEY=value` lines; 8 KB covers the
/// largest one the kernel writes for a USB device.
const DATAGRAM: usize = 8 * 1024;
/// Enough erroring ticks in a row to be a dead socket rather than a quiet one. At the
/// watcher's quarter-second tick this is sixteen seconds of a kernel that will not talk.
const GIVE_UP: usize = 64;

impl Watcher {
    /// Prefer the kernel's feed; fall back to sysfs, saying which was had and why. A
    /// box that gives neither still serves the startup list, and the daemon does not
    /// care which excuse it got.
    pub fn open() -> (Watcher, Kind, Option<String>) {
        #[cfg(unix)]
        if let Ok(fd) = socket::open(socket::KERNEL_GROUP) {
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
        let mut watcher = Watcher {
            kind: Kind::Sysfs,
            fd: None,
            buffer: Vec::new(),
            failures: 0,
            seen: 0,
        };
        let note = if cfg!(unix) {
            Some("no uevent socket; watching /sys/bus/usb/devices instead".to_string())
        } else {
            None
        };
        watcher.seen = signature();
        (watcher, Kind::Sysfs, note)
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// True once the tree has changed since this was last asked. Never blocks, never
    /// sleeps: what a change is worth is the caller's decision, not this one's.
    pub fn peek(&mut self) -> bool {
        #[cfg(unix)]
        if let Some(fd) = self.fd {
            match socket::ready(fd) {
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
            while let Some(n) = socket::take(fd, &mut self.buffer) {
                if let Some(event) = parse(&self.buffer[..n]) {
                    changed |= event.is_usb_change();
                }
            }
            return changed;
        }
        self.peek_sysfs()
    }

    /// Count a tick on which the kernel's socket could not be talked to, keep the sysfs
    /// account up to date meanwhile, and hand the watching over for good once the errors
    /// have gone on long enough to be the socket rather than a sleeping kernel.
    #[cfg(unix)]
    fn give_up(&mut self) -> bool {
        self.failures += 1;
        if self.failures >= GIVE_UP {
            if let Some(fd) = self.fd.take() {
                socket::shut(fd);
            }
            self.kind = Kind::Sysfs;
        }
        self.peek_sysfs()
    }

    fn peek_sysfs(&mut self) -> bool {
        let now = signature();
        let changed = now != self.seen;
        self.seen = now;
        changed
    }
}

#[cfg(unix)]
impl Drop for Watcher {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            socket::shut(fd);
        }
    }
}

/// The USB devices the kernel has, as one number. A replug moves at least one name into
/// the set or out of it, which is all a watcher has to notice; what the device *is* is
/// the backend's business, not this file's.
#[cfg(unix)]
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

#[cfg(not(unix))]
fn signature() -> u64 {
    0
}

/// A device rather than an interface or a port: `3-1` is the printer, `3-1:1.0` is one
/// of its interfaces, and reacting to the interface as well would double every reload
/// without adding one fact.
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
